// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::diff::IndexEntry;
use crate::engine::git_cli::{
    find_git_root, git_captured, git_captured_with_stdin, git_global, git_global_observed_with_env,
    git_rebase_with_todo, git_text, git_text_network, git_text_with_editor_file, git_with_stdin,
    git_with_timeout, is_git_repository, is_transient_git_lock_error, read_objects_batch,
    resolve_git_common_dir, resolve_git_dir, sandbox_join, validate_repo,
    without_credential_dialogs, BatchObject,
};
use crate::engine::git_reader::parse_status_records;
use crate::engine::git_reader::{
    config_entries_fresh, config_snapshot, config_snapshot_fresh, ConfigEntry,
};
use crate::engine::merge_tree::Move;
use crate::engine::process::{
    is_deferred_under_load, is_slot_wait_timeout, with_background_processes, BoundedRun,
    OutputStream, ProcessObserver, MAX_OUTPUT_BYTES, NETWORK_TIMEOUT,
};
use crate::engine::provenance::{
    forget_outgoing_notes, merge_fetched_notes, outgoing_notes, write_session_note,
    SessionEpisodeNote, PROVENANCE_NOTES_REFS,
};
use crate::engine::remote_error::explain as explain_remote_failure;
use crate::engine::remotes::PushDestination;
use crate::engine::repo_op::OperationKind;
use crate::engine::stash::{Made, PushError};
use crate::harness::host_command::Allowed;
use crate::harness::policy::shell_quote;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::leak_scan::range::{guard_push as guard_pushed_secrets, PushRefs};
use crate::leak_scan::staged::{
    guard_commit_with_message as guard_staged_secrets, guard_tag_message,
};
pub use crate::leak_scan::staged::{Policy as SecretPolicy, ShownFindings};
use crate::stack::{ParsedStackConfig, StackBranchMeta};
use crate::storage::commit_graph::{CommitGraphWriteOutcome, CommitGraphWritePlan};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const REPO_MUTATION_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Exclusive advisory lock on `<git_dir>/gitpulse/worktree.lock` (per-worktree)
/// or `<common_git_dir>/gitpulse/mutation.lock` (common-directory) held for the
/// lifetime of a mutation alongside the in-process mutex.
pub(crate) struct AdvisoryFileLock {
    file: std::fs::File,
}

impl Drop for AdvisoryFileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Lock tier for repository mutations.
///
/// Canonical lock order: [`LockTier::Worktree`] MUST always be acquired before
/// [`LockTier::Common`]. Acquiring a per-worktree lock while already holding a
/// common-directory lock on the same thread is a lock-order inversion and
/// panics immediately to prevent deadlocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockTier {
    /// Per-worktree lock (`$GIT_DIR/gitpulse/worktree.lock`).
    Worktree,
    /// Shared common-directory lock (`$GIT_COMMON_DIR/gitpulse/mutation.lock`).
    Common,
}

thread_local! {
    static COMMON_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn assert_canonical_lock_order(tier: LockTier) {
    if tier == LockTier::Worktree {
        let common_depth = COMMON_LOCK_DEPTH.with(std::cell::Cell::get);
        assert!(
            common_depth == 0,
            "lock-order inversion: attempted to acquire per-worktree lock while already holding \
             {common_depth} common-directory lock(s) (canonical order: worktree lock before common lock)"
        );
    }
}

static ACTIVE_GIT_MUTATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Number of in-process repository or worktree Git mutation guards currently
/// held. Consulted by the updater readiness gate before restarting.
pub fn active_git_mutation_count() -> usize {
    ACTIVE_GIT_MUTATIONS.load(std::sync::atomic::Ordering::Acquire)
}

pub struct RepoMutationLock {
    tier: LockTier,
    in_proc: Mutex<()>,
    cross_proc_path: Option<PathBuf>,
}

pub struct RepoMutationGuard<'a> {
    tier: LockTier,
    // Drop the cross-process flock before releasing the in-process mutex so
    // another thread in this process never wakes into a self-contended flock.
    _cross_proc: Option<AdvisoryFileLock>,
    _in_proc: std::sync::MutexGuard<'a, ()>,
}

impl<'a> RepoMutationGuard<'a> {
    fn new(
        tier: LockTier,
        cross_proc: Option<AdvisoryFileLock>,
        in_proc: std::sync::MutexGuard<'a, ()>,
    ) -> Self {
        ACTIVE_GIT_MUTATIONS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if tier == LockTier::Common {
            COMMON_LOCK_DEPTH.with(|d| d.set(d.get() + 1));
        }
        Self {
            tier,
            _cross_proc: cross_proc,
            _in_proc: in_proc,
        }
    }
}

impl Drop for RepoMutationGuard<'_> {
    fn drop(&mut self) {
        self._cross_proc.take();
        if self.tier == LockTier::Common {
            COMMON_LOCK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
        ACTIVE_GIT_MUTATIONS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

const STACKS_SCHEMA_VERSION: u32 = 1;

fn default_stacks_schema_version() -> u32 {
    STACKS_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StacksFile {
    #[serde(default = "default_stacks_schema_version")]
    version: u32,
    #[serde(default)]
    branches: HashMap<String, StackFileEntry>,
}

impl Default for StacksFile {
    fn default() -> Self {
        Self {
            version: STACKS_SCHEMA_VERSION,
            branches: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StackFileEntry {
    parent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_oid: Option<String>,
    /// See [`StackBranchMeta::one_of_several`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    one_of_several: bool,
}

fn open_mutation_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn acquire_mutation_file_lock(
    lock_path: &Path,
    timeout: std::time::Duration,
    deadline: Option<AskerDeadline>,
) -> Result<AdvisoryFileLock, CommandError> {
    let file = open_mutation_lock_file(lock_path).map_err(|e| {
        CommandError::from(format!(
            "cannot open repository mutation lock {}: {e}",
            lock_path.display()
        ))
    })?;
    let timeout_deadline = Instant::now() + timeout;
    let mut backoff_ms = 1u64;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(AdvisoryFileLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(err))
                if err.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(CommandError::from(format!(
                    "cannot lock repository mutation lock {}: {err}",
                    lock_path.display()
                )));
            }
        }
        if deadline.is_some_and(|d| d.has_passed()) {
            return Err(OP_DEADLINE_PASSED.into());
        }
        if Instant::now() >= timeout_deadline {
            return Err(CommandError::from(format!(
                "timed out after {}s waiting for repository mutation lock {}",
                timeout.as_secs(),
                lock_path.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(25);
    }
}

impl RepoMutationLock {
    pub fn tier(&self) -> LockTier {
        self.tier
    }

    pub fn cross_proc_path(&self) -> Option<&Path> {
        self.cross_proc_path.as_deref()
    }

    /// Waits for the lock. An error means that the lock file could not be opened,
    /// or that another process kept it past [`REPO_MUTATION_LOCK_TIMEOUT`];
    /// nothing is held then, and the next caller may try again.
    ///
    /// A mutation that panicked in this process does not refuse later ones: the
    /// mutex guards no data, and each caller reads the repository afresh.
    pub fn lock(&self) -> Result<RepoMutationGuard<'_>, CommandError> {
        assert_canonical_lock_order(self.tier);
        let in_proc = self
            .in_proc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cross_proc = match &self.cross_proc_path {
            None => None,
            Some(path) => Some(acquire_mutation_file_lock(
                path,
                REPO_MUTATION_LOCK_TIMEOUT,
                None,
            )?),
        };
        Ok(RepoMutationGuard::new(self.tier, cross_proc, in_proc))
    }

    pub fn try_lock(
        &self,
    ) -> Result<RepoMutationGuard<'_>, std::sync::TryLockError<RepoMutationGuard<'_>>> {
        assert_canonical_lock_order(self.tier);
        let (in_proc, poisoned) = match self.in_proc.try_lock() {
            Ok(guard) => (guard, false),
            Err(std::sync::TryLockError::Poisoned(poison)) => (poison.into_inner(), true),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(std::sync::TryLockError::WouldBlock);
            }
        };
        let cross_proc = match &self.cross_proc_path {
            None => None,
            Some(path) => {
                let Ok(file) = open_mutation_lock_file(path) else {
                    return Err(std::sync::TryLockError::WouldBlock);
                };
                match file.try_lock() {
                    Ok(()) => Some(AdvisoryFileLock { file }),
                    Err(_) => return Err(std::sync::TryLockError::WouldBlock),
                }
            }
        };
        let guard = RepoMutationGuard::new(self.tier, cross_proc, in_proc);
        if poisoned {
            Err(std::sync::TryLockError::Poisoned(
                std::sync::PoisonError::new(guard),
            ))
        } else {
            Ok(guard)
        }
    }

    pub(crate) fn lock_asked(
        &self,
        deadline: Option<AskerDeadline>,
    ) -> Result<RepoMutationGuard<'_>, CommandError> {
        assert_canonical_lock_order(self.tier);
        let fallback_deadline = Instant::now() + REPO_MUTATION_LOCK_TIMEOUT;
        let mut backoff_ms = 1u64;
        let in_proc = loop {
            match self.in_proc.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(poison)) => break poison.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if deadline.is_some_and(|d| d.has_passed()) {
                        return Err(OP_DEADLINE_PASSED.into());
                    }
                    if deadline.is_none() && Instant::now() >= fallback_deadline {
                        return Err("Timed out waiting for repository mutation lock".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(25);
                }
            }
        };
        let cross_proc = match &self.cross_proc_path {
            None => None,
            Some(path) => Some(acquire_mutation_file_lock(
                path,
                REPO_MUTATION_LOCK_TIMEOUT,
                deadline,
            )?),
        };
        Ok(RepoMutationGuard::new(self.tier, cross_proc, in_proc))
    }
}

/// Common-directory lock (`$GIT_COMMON_DIR/gitpulse/mutation.lock`) for
/// shared object-store, ref-namespace, and worktree-lifecycle operations.
pub fn repo_mutation_lock(canon: &Path) -> Arc<RepoMutationLock> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<RepoMutationLock>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let common = resolve_git_common_dir(canon).ok();
    let cross_proc_path = common
        .as_ref()
        .filter(|dir| dir.is_dir())
        .map(|dir| dir.join("gitpulse").join("mutation.lock"));
    let key = common.unwrap_or_else(|| canon.to_path_buf());
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 64 {
        map.retain(|_, arc| Arc::strong_count(arc) > 1);
    }
    map.entry(key)
        .or_insert_with(|| {
            Arc::new(RepoMutationLock {
                tier: LockTier::Common,
                in_proc: Mutex::new(()),
                cross_proc_path,
            })
        })
        .clone()
}

/// Per-worktree lock (`$GIT_DIR/gitpulse/worktree.lock`) for worktree-local
/// mutations (staging, commits, checkouts, discards, stashes, and checkpoint
/// restores). Linked worktrees have distinct `$GIT_DIR` paths and never block
/// each other or wait on common-directory operations like `fetch`.
pub fn worktree_mutation_lock(canon: &Path) -> Arc<RepoMutationLock> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<RepoMutationLock>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let git_dir = resolve_git_dir(canon).ok();
    let cross_proc_path = git_dir
        .as_ref()
        .filter(|dir| dir.is_dir())
        .map(|dir| dir.join("gitpulse").join("worktree.lock"));
    let key = git_dir.unwrap_or_else(|| canon.to_path_buf());
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 128 {
        map.retain(|_, arc| Arc::strong_count(arc) > 1);
    }
    map.entry(key)
        .or_insert_with(|| {
            Arc::new(RepoMutationLock {
                tier: LockTier::Worktree,
                in_proc: Mutex::new(()),
                cross_proc_path,
            })
        })
        .clone()
}

/// Upper bound on commits replayed by one cherry-pick or revert call.
///
/// A replay is a sequence of merges; an unbounded list from a "select all"
/// click would park the repository in a sequencer thousands of steps deep with
/// no realistic way back out.
const MAX_REPLAY_COMMITS: usize = 200;

/// Validate selection bounds before planning policy checks or Git commands.
const MAX_INDEX_PATHS: usize = 20_000;
const MAX_INDEX_PATH_BYTES: usize = 4 * 1024 * 1024;
/// Leave room for Git's executable and quoting within Windows' command limit.
pub(crate) const MAX_INDEX_ARGV_BYTES: usize = 12 * 1024;
const MAX_INDEX_CHUNK_PATHS: usize = 128;
/// The most paths Manvi's gate reads on one `git checkout` or `git rm` line. It
/// refuses a longer one whole, so a bigger selection is judged in several lines.
pub(crate) const MAX_GATED_DISCARD_PATHS: usize = 64;
/// ASCII files staged by one `git add` in [`GitWriter::stage_files_attributed`];
/// the bound on its stdin (about 150 KiB at typical note paths). Non-ASCII
/// names in a batch cost further processes, in chunks of
/// [`MAX_INDEX_CHUNK_PATHS`].
const STAGE_BATCH_PATHS: usize = 2_500;
/// Extra `git add` runs one call may spend halving failed batches to find the
/// file at fault. Bounds the cost of many bad files to a constant.
const STAGE_SPLIT_BUDGET: usize = 64;

/// What a checkout left behind. `detached` is read from HEAD after the switch,
/// not assumed from which entry point ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutOutcome {
    pub detached: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndexAction {
    Stage,
    Unstage,
    #[serde(rename = "intent_to_add")]
    IntentToAdd,
}

/// Index flag mutation applied via `git update-index` to tracked paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndexFlagAction {
    AssumeUnchanged,
    NoAssumeUnchanged,
    SkipWorktree,
    NoSkipWorktree,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StashSaveOptions {
    pub include_untracked: bool,
    pub keep_index: bool,
    /// Stash only these repository-relative paths. Empty stashes everything.
    /// Each is passed as a `:(literal)` pathspec, so `*` is a file name.
    pub paths: Vec<String>,
    /// Stash what is staged and nothing else. Goes with none of the above.
    pub staged_only: bool,
}

/// Git's `--staged` form takes a message, so one stands in when none is typed.
const STAGED_MESSAGE: &str = "Staged changes";

fn staged_message(message: Option<&str>) -> &str {
    message
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(STAGED_MESSAGE)
}

impl Default for StashSaveOptions {
    fn default() -> Self {
        Self {
            include_untracked: true,
            keep_index: false,
            paths: Vec::new(),
            staged_only: false,
        }
    }
}

impl StashSaveOptions {
    /// The argv, program included, that the gate judges and the writer runs.
    pub fn argv(&self, message: Option<&str>) -> HostCommand {
        // One fixed form; [`Self::validate_staged`] refuses the other options.
        if self.staged_only {
            return HostCommand::git(["stash", "push", "--staged"])
                .text_for("-m", staged_message(message));
        }
        let mut argv = HostCommand::git(["stash", "push"])
            .word_if(self.include_untracked, "-u")
            .word_if(self.keep_index, "--keep-index");
        if let Some(message) = message {
            argv = argv.text_for("-m", message);
        }
        if !self.paths.is_empty() {
            argv = argv.word("--");
            let mut seen = HashSet::new();
            for path in &self.paths {
                if seen.insert(path.as_str()) {
                    argv = argv.literal_path(path);
                }
            }
        }
        argv
    }

    fn validate_staged(&self) -> Result<(), CommandError> {
        if self.staged_only && (self.include_untracked || self.keep_index || !self.paths.is_empty())
        {
            return Err("Staged changes only can't be combined with other stash options.".into());
        }
        Ok(())
    }

    /// Checks the selected paths stay inside `repo` and fit one command line.
    /// Stashing a selection runs as one `stash push`, so it cannot be split
    /// into chunks the way staging is.
    fn validate_paths(&self, repo: &Path) -> Result<(), CommandError> {
        if self.paths.is_empty() {
            return Ok(());
        }
        let literal = literal_paths(repo, &self.paths)?;
        let bytes: usize = literal.iter().map(|path| path.len() + 1).sum();
        if bytes > MAX_INDEX_ARGV_BYTES {
            return Err(format!(
                "The {} selected paths are too long to stash in one command; \
                 stash fewer files or the whole working tree",
                literal.len()
            )
            .into());
        }
        Ok(())
    }

    /// Refuses, before anything runs, the chosen paths `git stash push -u` is
    /// known to fail on:
    ///
    /// - a path the index has nothing at (a staged removal, the old name of a
    ///   staged rename, a path that is not there);
    /// - with `--keep-index`, a new file.
    ///
    /// What Git refuses without saving or changing anything is left to Git.
    /// A file and a folder that changed places are [`crate::engine::stash::push`]'s
    /// to refuse, for a selection and for the whole working tree.
    fn refuse_half_way_selections(&self, repo: &Path) -> Result<(), CommandError> {
        if self.paths.is_empty() || !self.include_untracked {
            return Ok(());
        }
        let specs: Vec<String> = self
            .paths
            .iter()
            .map(|path| format!(":(literal){path}"))
            .collect();
        let mut listing = vec!["ls-files", "-z", "--"];
        listing.extend(specs.iter().map(String::as_str));
        let indexed = git_text(repo, &listing)?;
        let status = git_text(
            repo,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
            ],
        )?;
        let records = parse_status_records(status.as_bytes());

        let chosen: Vec<&str> = self
            .paths
            .iter()
            .map(|path| path.trim_end_matches('/'))
            .collect();
        // The path itself, or something below it when it names a folder.
        let under = |entry: &str, path: &str| {
            entry
                .strip_prefix(path)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let in_index = |path: &str| indexed.split('\0').any(|entry| under(entry, path));
        let marked = |path: &str, mark: char| {
            records
                .iter()
                .any(|record| record.index_status == mark && under(&record.path, path))
        };

        let any_indexed = chosen.iter().any(|path| in_index(path));
        let mut gone = Vec::new();
        let mut only_new = Vec::new();
        for path in chosen.iter().copied().filter(|path| !in_index(path)) {
            let (new, removed) = (marked(path, '?'), marked(path, 'D'));
            if new && self.keep_index {
                only_new.push(path);
            } else if !new && (removed || std::fs::symlink_metadata(repo.join(path)).is_err())
                || new && removed && !any_indexed
            {
                gone.push(path);
            }
        }
        if !gone.is_empty() {
            return Err(format!(
                "Nothing was stashed. Git has no file to stash at {} (a staged removal, or the \
                 old name of a staged rename). Leave it out, or commit the staged change first.",
                first_few(&gone)
            )
            .into());
        }
        if !only_new.is_empty() {
            return Err(format!(
                "Nothing was stashed. With \"Keep staged changes\" on, Git cannot stash new \
                 files: {}. Leave out \"Keep staged changes\" or the new files.",
                first_few(&only_new)
            )
            .into());
        }
        Ok(())
    }
}

/// The first five paths, and how many more.
fn first_few(paths: &[&str]) -> String {
    let mut text = paths[..paths.len().min(5)].join(", ");
    if paths.len() > 5 {
        text.push_str(&format!(" and {} more", paths.len() - 5));
    }
    text
}

/// How a pull joins the two histories. The default leaves it all to git's own
/// settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PullOptions {
    /// `Some(true)` rebases local commits onto the upstream, `Some(false)`
    /// merges, `None` leaves it to `pull.rebase`.
    pub rebase: Option<bool>,
    /// Moves the branch forward or refuses; never merges or rebases.
    pub ff_only: bool,
    /// Sets uncommitted changes aside for the pull and puts them back after it.
    pub autostash: bool,
}

/// Ends the output of a pull that could not put the changes it set aside back.
/// Git says so only on stderr and still exits with success. The interface shows
/// this sentence (`AUTOSTASH_KEPT` in `src/lib/repos/pullOptions.ts`).
const AUTOSTASH_KEPT: &str = "Pulled, but your uncommitted changes conflict with what came in. \
     They are kept in the Stash list.";

/// The command an autostash setting is read for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Autostash {
    Merge,
    /// `rebase` is what the pull's own words say, if they say.
    Pull {
        rebase: Option<bool>,
    },
}

/// A boolean setting; `None` when unset. One Git cannot read as a boolean counts
/// as on: Git either refuses it or, for `pull.rebase=merges`, rebases.
pub(crate) fn config_flag(repo: &Path, name: &str) -> Result<Option<bool>, CommandError> {
    let run = git_captured(repo, &["config", "--type=bool", "--get", name])?;
    Ok(match run.status_code {
        1 => None,
        0 => Some(String::from_utf8_lossy(&run.stdout).trim() != "false"),
        _ => Some(true),
    })
}

/// Whether the command would stash before it runs, as Git 2.54 and 2.56 decide:
/// `pull.autostash` alone when set; else `rebase.autostash` for a pull that
/// rebases; else `merge.autostash`, which the branch's `mergeoptions` overrides.
fn autostash_is_on(repo: &Path, how: Autostash) -> Result<bool, CommandError> {
    let branch = crate::engine::git_reader::head_branch(repo)?;
    let merging = || -> Result<bool, CommandError> {
        if let Some(branch) = &branch {
            let options = config_get_exact(repo, &format!("branch.{branch}.mergeoptions"))?;
            let said = options.as_deref().and_then(|options| {
                options
                    .split_whitespace()
                    .rev()
                    .find_map(|word| match word {
                        "--autostash" => Some(true),
                        "--no-autostash" => Some(false),
                        _ => None,
                    })
            });
            if let Some(said) = said {
                return Ok(said);
            }
        }
        Ok(config_flag(repo, "merge.autostash")?.unwrap_or(false))
    };
    let Autostash::Pull { rebase } = how else {
        return merging();
    };
    if let Some(set) = config_flag(repo, "pull.autostash")? {
        return Ok(set);
    }
    let rebasing = match rebase {
        Some(said) => said,
        None => {
            let own = match &branch {
                Some(branch) => config_flag(repo, &format!("branch.{branch}.rebase"))?,
                None => None,
            };
            match own {
                Some(set) => set,
                None => config_flag(repo, "pull.rebase")?.unwrap_or(false),
            }
        }
    };
    if rebasing {
        Ok(config_flag(repo, "rebase.autostash")?.unwrap_or(false))
    } else {
        merging()
    }
}

/// How [`GitWriter::merge_branch`] joins a branch into the checked-out one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeMode {
    /// Fast-forward when possible, otherwise a merge commit: git's default.
    #[default]
    Default,
    /// Only move the branch forward; refuse when a merge commit is needed.
    FfOnly,
    /// Always record a merge commit, even when a fast-forward was possible.
    NoFf,
    /// Stage the branch's combined changes and commit them as one commit
    /// with no merge parent.
    Squash,
}

/// Options for [`GitWriter::clone_repo_with`]. The default is a plain clone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CloneOptions {
    /// Check out this branch (or tag) instead of the remote's default.
    pub branch: Option<String>,
    /// Shallow clone: only the most recent `depth` commits.
    pub depth: Option<u32>,
    /// Also clone and check out every submodule.
    pub recurse_submodules: bool,
    /// Do not fetch Git LFS objects during the clone (`GIT_LFS_SKIP_SMUDGE=1`):
    /// files stay as pointer files. For a clone whose content is untrusted and
    /// only read, such as a mod.
    pub skip_lfs_smudge: bool,
}

/// Deepest history a shallow clone may ask for; deeper is a full clone.
pub const MAX_CLONE_DEPTH: u32 = 1_000_000;

impl CloneOptions {
    fn validate(&self) -> Result<(), CommandError> {
        if let Some(branch) = &self.branch {
            validate_short_ref_name(branch)?;
        }
        if let Some(depth) = self.depth {
            if depth == 0 || depth > MAX_CLONE_DEPTH {
                return Err(format!("Clone depth must be between 1 and {MAX_CLONE_DEPTH}").into());
            }
        }
        Ok(())
    }

    /// Environment the clone's git child gets beyond the scrubbed default.
    fn child_env(&self) -> Vec<(&'static str, &'static str)> {
        if self.skip_lfs_smudge {
            vec![("GIT_LFS_SKIP_SMUDGE", "1")]
        } else {
            Vec::new()
        }
    }

    /// `clone` and its options, up to and including the `--` before the URL.
    fn argv(&self) -> Vec<String> {
        let mut argv = vec!["clone".to_string(), "--progress".to_string()];
        if let Some(branch) = &self.branch {
            argv.extend(["--branch".to_string(), branch.clone()]);
        }
        if let Some(depth) = self.depth {
            argv.extend(["--depth".to_string(), depth.to_string()]);
        }
        if self.recurse_submodules {
            argv.push("--recurse-submodules".to_string());
        }
        argv.push("--".to_string());
        argv
    }
}

/// Options for [`GitWriter::fetch_with`]. The default preserves legacy fetch
/// behavior (`git fetch --all --prune` when no remote is set, or
/// `git fetch <remote>` for a single remote).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FetchOptions {
    /// Override `--prune`. `None` prunes when fetching all remotes and does not
    /// prune a single remote; `Some(true)` forces `--prune`; `Some(false)` omits
    /// `--prune` unless `prune_tags` is also enabled.
    pub prune: Option<bool>,
    /// Fetch all tags from the remote (`--tags`).
    pub tags: bool,
    /// Prune local tags that no longer exist on the remote (`--prune-tags`).
    /// Always implies `--prune` because Git ignores `--prune-tags` without it.
    /// Needs one named remote and, when it would delete anything,
    /// `confirmed_prune_tags`.
    pub prune_tags: bool,
    /// The [`crate::engine::remotes::PruneTagsPreview::token`] of the tags the
    /// person agreed to delete. Not a Git flag.
    pub confirmed_prune_tags: Option<String>,
    /// Deepen a shallow repository's history by this many commits (`--deepen <N>`).
    pub deepen: Option<u32>,
    /// Convert a shallow repository into a complete one (`--unshallow`).
    pub unshallow: bool,
}

/// Options for [`GitWriter::plan_push_with_options`]. The default preserves legacy push
/// behavior with no extra flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PushOptions {
    /// Push annotated tags reachable from the pushed commits (`--follow-tags`).
    pub follow_tags: bool,
    /// Require the remote to update all refs or none (`--atomic`).
    pub atomic: bool,
}

impl FetchOptions {
    /// Rejects invalid or contradictory fetch flags before spawning Git.
    pub fn validate(&self) -> Result<(), CommandError> {
        if self.deepen.is_some() && self.unshallow {
            return Err("Cannot combine deepen with unshallow in the same fetch".into());
        }
        if let Some(deepen) = self.deepen {
            if deepen == 0 || deepen > MAX_CLONE_DEPTH {
                return Err(format!("Fetch deepen must be between 1 and {MAX_CLONE_DEPTH}").into());
            }
        }
        Ok(())
    }

    /// [`Self::validate`], plus what depends on where the fetch goes. Pruning
    /// tags against all remotes would let each one delete the tags only another
    /// one has, and depth options do not reach any of them, so both are refused
    /// without a named remote.
    pub fn validate_for(&self, remote: Option<&str>) -> Result<(), CommandError> {
        self.validate()?;
        if self.prune_tags && remote.is_none() {
            return Err("Choose one remote to prune tags. With all remotes, each one would delete the tags only another one has.".into());
        }
        // `git fetch --all` does not pass depth options on to each remote's
        // fetch, so it would report success and leave the history shallow.
        if remote.is_none() && (self.deepen.is_some() || self.unshallow) {
            return Err("Choose one remote to deepen or unshallow".into());
        }
        Ok(())
    }

    /// Refuses a tag-pruning fetch from `remote` unless the tags it would
    /// delete now are the ones that were confirmed. Nothing to delete needs no
    /// confirmation.
    fn require_confirmed_prune(&self, repo: &Path, remote: &str) -> Result<(), CommandError> {
        if !self.prune_tags {
            return Ok(());
        }
        let now = crate::engine::remotes::tags_to_prune(repo, remote)?;
        if now.total == 0 || self.confirmed_prune_tags.as_deref() == Some(now.token.as_str()) {
            return Ok(());
        }
        let tags = if now.total == 1 { "tag" } else { "tags" };
        Err(if self.confirmed_prune_tags.is_some() {
            format!(
                "The tags to delete changed since you confirmed: it is now {} local {tags} that '{remote}' does not have. Nothing was fetched. Fetch again to review them.",
                now.total
            )
        } else {
            format!(
                "This fetch would delete {} local {tags} that '{remote}' does not have. Nothing was fetched. Review them and confirm first.",
                now.total
            )
        }
        .into())
    }
}

/// One step of a clone as git reports it: `Receiving objects` at 45%.
/// `percent` is `None` for a step git does not count (`Cloning into …`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneProgress {
    pub phase: String,
    pub percent: Option<u8>,
}

impl CloneProgress {
    /// Reads one line of git's progress (`LC_MESSAGES=C`, so the phrases are
    /// stable). `None` for anything that is not a progress report.
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        let line = line.strip_prefix("remote:").map_or(line, str::trim);
        if line.is_empty()
            || ["fatal:", "error:", "warning:", "hint:"]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        {
            return None;
        }
        let Some((phase, rest)) = line.split_once(':') else {
            return line.starts_with("Cloning into").then(|| Self {
                phase: "Cloning".into(),
                percent: None,
            });
        };
        let phase = phase.trim();
        if phase.is_empty()
            || phase.len() > 64
            || !phase.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
        {
            return None;
        }
        let percent = rest
            .split_once('%')
            .and_then(|(number, _)| number.trim().parse::<u8>().ok().filter(|n| *n <= 100));
        Some(Self {
            phase: phase.to_string(),
            percent,
        })
    }
}

/// Splits git's stderr into progress lines (git rewrites one line with `\r`)
/// and hands each change of phase or percentage to `sink`. The runner polls
/// `cancel` and stops git once it is set.
struct CloneProgressObserver<'a> {
    pending: Vec<u8>,
    last: Option<CloneProgress>,
    sink: &'a mut dyn FnMut(&CloneProgress),
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl CloneProgressObserver<'_> {
    /// A partial line longer than this is not progress; drop it.
    const MAX_PENDING: usize = 4096;
}

impl ProcessObserver for CloneProgressObserver<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        if !matches!(stream, OutputStream::Stderr) {
            return;
        }
        for &byte in bytes {
            if byte == b'\r' || byte == b'\n' {
                let line = String::from_utf8_lossy(&self.pending).into_owned();
                self.pending.clear();
                if let Some(progress) = CloneProgress::parse(&line) {
                    if self.last.as_ref() != Some(&progress) {
                        (self.sink)(&progress);
                        self.last = Some(progress);
                    }
                }
            } else if self.pending.len() < Self::MAX_PENDING {
                self.pending.push(byte);
            }
        }
    }
}

type CloneCancels = HashMap<String, Arc<std::sync::atomic::AtomicBool>>;

/// Cancel flags of the clones in flight, by progress id (or an internal key
/// for a caller that gave none, so a quit still reaches it).
fn clone_cancels() -> &'static Mutex<CloneCancels> {
    static CANCELS: OnceLock<Mutex<CloneCancels>> = OnceLock::new();
    CANCELS.get_or_init(Default::default)
}

/// A cancel that arrived before its clone registered, by progress id. A clone
/// that registers within [`CLONE_CANCEL_INTENT_LIFETIME`] of it starts already
/// cancelled, so an early Cancel is not lost to the window between the click
/// and the registration.
fn clone_cancel_intents() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    static INTENTS: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
    INTENTS.get_or_init(Default::default)
}

/// How long an unanswered Cancel waits for its clone to register.
const CLONE_CANCEL_INTENT_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5);

/// Registers a clone's cancel flag (already set when a cancel was waiting for
/// it) and unregisters it, with any unclaimed cancel, however the clone ends.
struct CloneCancelRegistration(String);

impl CloneCancelRegistration {
    fn register(progress_id: Option<&str>) -> (Self, Arc<std::sync::atomic::AtomicBool>) {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        static UNNAMED: AtomicU64 = AtomicU64::new(0);
        let key = match progress_id.filter(|id| !id.is_empty()) {
            Some(id) => id.to_string(),
            None => format!("unnamed clone {}", UNNAMED.fetch_add(1, Ordering::Relaxed)),
        };
        // Under the flags lock, the one a cancel takes before it records an
        // intent: a cancel is either seen here or finds this flag.
        let mut flags = clone_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let waiting = clone_cancel_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key)
            .is_some_and(|asked| asked.elapsed() <= CLONE_CANCEL_INTENT_LIFETIME);
        let flag = Arc::new(AtomicBool::new(waiting));
        flags.insert(key.clone(), Arc::clone(&flag));
        (Self(key), flag)
    }
}

impl Drop for CloneCancelRegistration {
    fn drop(&mut self) {
        clone_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
        clone_cancel_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Sets every flag in `flags` and says how many there were.
fn signal_clones(flags: &CloneCancels) -> usize {
    for flag in flags.values() {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    flags.len()
}

/// What a cancelled clone returns. Same kind as a stopped fetch, pull or push,
/// so the frontend says it was cancelled instead of showing a fault.
fn clone_cancelled() -> CommandError {
    CommandError::typed(IpcErrorKind::RemoteCancelled, "Clone cancelled")
}

/// Git's diagnosis of a failed clone, without the progress lines that fill
/// its stderr: what is left is the `fatal:` and its context.
fn clone_failure(run: &BoundedRun) -> String {
    let stderr = String::from_utf8_lossy(&run.stderr);
    let lines: Vec<&str> = stderr
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !CloneProgress::parse(line)
                    .is_some_and(|p| p.percent.is_some() || line.ends_with(", done."))
        })
        .collect();
    let tail = lines[lines.len().saturating_sub(20)..].join("\n");
    if tail.is_empty() {
        format!("git clone failed with status {}", run.status_code)
    } else if tail.len() > 2000 {
        let mut cut = tail.len() - 2000;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        format!("…{}", &tail[cut..])
    } else {
        tail
    }
}

/// What [`GitWriter::auto_fetch`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum AutoFetchOutcome {
    Fetched,
    /// Nothing ran. Not a failure: the next tick tries again.
    Skipped {
        reason: String,
    },
}

/// The argv, program included, of an automatic fetch. No `--prune`: an
/// unattended run only adds remote-tracking refs, never removes one. Nor a
/// tag: see [`GitWriter::fetch_argv`] on `--no-prune-tags`.
pub const AUTO_FETCH_ARGV: [&str; 5] = ["git", "fetch", "--all", "--no-prune-tags", "--quiet"];

/// An automatic fetch holds the repository's mutation lock while it runs,
/// so it gets a short deadline: a slow network must not keep a user's
/// commit waiting behind a fetch nobody asked for just now.
pub const AUTO_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The argv, program included, of the user-clicked commit-graph write (Owner
/// Decision 3). `--changed-paths` is included because the bench
/// (docs/PERFORMANCE.md, 2026-10-16) puts Bloom filters at about 3x on a path
/// log and 2x on blame at 50k commits on top of the graph, and file history and
/// blame are screens GitPulse opens constantly; without it a graph that lacks
/// Bloom data could never be fixed from the button. No `--split` (one file, no
/// chain to maintain) and no `git config`: `core.commitGraph` and
/// `gc.writeCommitGraph` are never touched.
pub const COMMIT_GRAPH_WRITE_ARGV: [&str; 5] = [
    "git",
    "commit-graph",
    "write",
    "--reachable",
    "--changed-paths",
];

/// A write that has not finished by now is killed, so a huge repository
/// cannot leave a click running forever.
pub const COMMIT_GRAPH_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Git's own output for a graph write is a line or two of progress.
const COMMIT_GRAPH_WRITE_OUTPUT_CAP: usize = 256 * 1024;

/// Lock files a `commit-graph write` holds under `objects/info`, relative to
/// the common dir. A write that git cannot clean up after (SIGKILL) leaves one.
const COMMIT_GRAPH_LOCKS: [&str; 2] = [
    "objects/info/commit-graph.lock",
    "objects/info/commit-graphs/commit-graph-chain.lock",
];

type CommitGraphFlight = Result<CommitGraphWriteOutcome, CommandError>;

/// One write per common directory, however many worktrees or clicks ask.
fn commit_graph_flights() -> &'static crate::singleflight::SingleFlight<PathBuf, CommitGraphFlight>
{
    static FLIGHTS: OnceLock<crate::singleflight::SingleFlight<PathBuf, CommitGraphFlight>> =
        OnceLock::new();
    FLIGHTS.get_or_init(Default::default)
}

/// Cancel flags of the writes in flight, by common directory.
fn commit_graph_cancels() -> &'static Mutex<HashMap<PathBuf, Arc<std::sync::atomic::AtomicBool>>> {
    static CANCELS: OnceLock<Mutex<HashMap<PathBuf, Arc<std::sync::atomic::AtomicBool>>>> =
        OnceLock::new();
    CANCELS.get_or_init(Default::default)
}

struct CommitGraphCancel(Arc<std::sync::atomic::AtomicBool>);

impl ProcessObserver for CommitGraphCancel {
    fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A stop that arrived before its write registered, by common directory. A
/// write that registers within [`COMMIT_GRAPH_STOP_INTENT_LIFETIME`] of it
/// starts already stopped, so a Stop is not lost to the window between the
/// click and the registration. Cleared when a write ends.
fn commit_graph_stop_intents() -> &'static Mutex<HashMap<PathBuf, std::time::Instant>> {
    static INTENTS: OnceLock<Mutex<HashMap<PathBuf, std::time::Instant>>> = OnceLock::new();
    INTENTS.get_or_init(Default::default)
}

/// How long an unanswered Stop waits for its write to register.
const COMMIT_GRAPH_STOP_INTENT_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5);

/// Oldest git whose `commit-graph write` accepts `--changed-paths`. Older gits
/// refuse the argv, so neither the plan nor the writer offers it. The minimum
/// is the capability table's row; this is its name here.
pub(crate) const COMMIT_GRAPH_CHANGED_PATHS_GIT: (u32, u32, u32) =
    crate::engine::git_cli::COMMIT_GRAPH_CHANGED_PATHS;

/// Registers a write's cancel flag (already set when a stop was waiting for
/// it) and unregisters it, with any unclaimed stop, however the run ends.
struct CancelRegistration(PathBuf);

impl CancelRegistration {
    fn register(common: &Path) -> (Self, Arc<std::sync::atomic::AtomicBool>) {
        // Under the flags lock, the one a stop takes before it records an
        // intent: a stop is either seen here or finds this flag.
        let mut flags = commit_graph_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let waiting = commit_graph_stop_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(common)
            .is_some_and(|asked| asked.elapsed() <= COMMIT_GRAPH_STOP_INTENT_LIFETIME);
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(waiting));
        flags.insert(common.to_path_buf(), Arc::clone(&flag));
        (Self(common.to_path_buf()), flag)
    }
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        commit_graph_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
        commit_graph_stop_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Whether a commit-graph write is running in `common_dir` right now. The
/// Storage panel reads it so a remounted panel shows the write and can stop it.
pub(crate) fn commit_graph_write_running(common_dir: &Path) -> bool {
    commit_graph_cancels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(common_dir)
}

/// The commit-graph lock files that exist under `common_dir`.
fn commit_graph_locks(common_dir: &Path) -> Vec<PathBuf> {
    COMMIT_GRAPH_LOCKS
        .iter()
        .map(|lock| common_dir.join(lock))
        .filter(|lock| lock.exists())
        .collect()
}

/// Each lock file with how long ago it was last modified, for a message. A lock
/// is never deleted by GitPulse: only a person can know that no git process is
/// behind it, so the message names the path and the age and leaves the removal
/// to them.
fn commit_graph_lock_report(locks: &[PathBuf]) -> String {
    locks
        .iter()
        .map(|lock| {
            let age = std::fs::metadata(lock)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .map(|age| format!("last modified {} s ago", age.as_secs()))
                .unwrap_or_else(|| "modification time unknown".to_string());
            format!("{} ({age})", lock.display())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The sentence appended to a stopped or failed write that left a lock behind.
fn commit_graph_lock_remedy(locks: &[PathBuf]) -> String {
    format!(
        "{}. If no git process is running in this repository, delete that file yourself; \
         Waylode never removes a commit-graph lock",
        commit_graph_lock_report(locks)
    )
}

/// A squash merge that did not complete. The distinction matters to the
/// caller: before the commit nothing is staged; after it, the squash is.
#[derive(Debug)]
pub(crate) enum SquashFailure {
    /// The gate or an identity guard refused before git ran; nothing was
    /// started and the index is as it was.
    Merge(CommandError),
    /// `git merge --squash` itself failed, so it was started: a conflict
    /// leaves unmerged entries and `SQUASH_MSG` behind. The caller that owns
    /// the checkout restores it with [`GitWriter::rollback_failed_merge_gated`].
    Conflict(CommandError),
    /// The changes are staged but the commit failed (a refusing hook, an
    /// identity problem). The message says how to finish or undo it.
    Commit(CommandError),
}

impl SquashFailure {
    pub(crate) fn into_error(self) -> CommandError {
        match self {
            SquashFailure::Merge(error)
            | SquashFailure::Conflict(error)
            | SquashFailure::Commit(error) => error,
        }
    }
}

impl IndexAction {
    fn argv(self) -> Vec<String> {
        match self {
            Self::Stage => vec!["git".into(), "add".into(), "--".into()],
            // Path-limited reset only changes the index and also works on an
            // unborn branch. `restore --staged` requires an existing HEAD.
            Self::Unstage => vec!["git".into(), "reset".into(), "--quiet".into(), "--".into()],
            // Register untracked paths in the index without staging their
            // content so subsequent `git diff` / `git apply --cached` can stage
            // individual hunks.
            Self::IntentToAdd => vec!["git".into(), "add".into(), "-N".into(), "--".into()],
        }
    }
}

impl IndexFlagAction {
    fn argv(self) -> Vec<String> {
        let flag = match self {
            Self::AssumeUnchanged => "--assume-unchanged",
            Self::NoAssumeUnchanged => "--no-assume-unchanged",
            Self::SkipWorktree => "--skip-worktree",
            Self::NoSkipWorktree => "--no-skip-worktree",
        };
        vec![
            "git".into(),
            "update-index".into(),
            flag.into(),
            "--".into(),
        ]
    }
}

/// `paths` split into argv lines that each begin with `prefix` and stay inside
/// the command-length and path-count bounds. Always at least one line, so an
/// empty `paths` yields the bare `prefix`.
fn index_chunks(prefix: &[String], paths: &[String]) -> Vec<Vec<String>> {
    let mut chunks = Vec::new();
    let mut argv = prefix.to_vec();
    let mut bytes = 128usize;
    for path in paths {
        // At most two bytes of escaping/UTF-16 storage per UTF-8 byte.
        let cost = path.len() * 2 + 4;
        if argv.len() > prefix.len()
            && (bytes + cost > MAX_INDEX_ARGV_BYTES
                || argv.len() - prefix.len() >= MAX_INDEX_CHUNK_PATHS)
        {
            chunks.push(argv);
            argv = prefix.to_vec();
            bytes = 128;
        }
        bytes += cost;
        argv.push(path.clone());
    }
    chunks.push(argv);
    chunks
}

fn plain_index_paths(repo: &Path, files: &[String]) -> Result<Vec<String>, CommandError> {
    if files.is_empty() || files.len() > MAX_INDEX_PATHS {
        return Err(format!("Select between 1 and {MAX_INDEX_PATHS} paths").into());
    }
    let mut bytes = 0usize;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for file in files {
        sandbox_join(repo, file)?;
        if file.len() > 4096 {
            return Err("A selected path exceeds 4096 bytes".into());
        }
        bytes = bytes.saturating_add(file.len() + 16);
        if bytes > MAX_INDEX_PATH_BYTES {
            return Err("Selected paths exceed the 4 MiB request limit".into());
        }
        if seen.insert(file) {
            paths.push(file.clone());
        }
    }
    Ok(paths)
}

fn literal_paths(repo: &Path, files: &[String]) -> Result<Vec<String>, CommandError> {
    Ok(plain_index_paths(repo, files)?
        .into_iter()
        .map(|file| format!(":(literal){file}"))
        .collect())
}

/// Creates each folder in `levels` (shallowest first) and records the ones this
/// call made. A level that appeared since the caller looked (a neighbour made
/// it) is not ours: it is neither recorded, so a failure never removes it, nor
/// an error, as `create_dir_all` also tolerated it.
///
/// The folders are made and the parent is pinned in one walk that never
/// follows a symlink ([`crate::fs_entry::pin_parent_recording`]), so a level
/// swapped for a link between the policy check and here is refused instead of
/// redirecting the move out of the repository. The returned pin keeps that
/// parent's identity for the rename that follows.
fn create_destination_parents(
    to_abs: &std::path::Path,
    created: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<PinnedParents> {
    #[cfg(unix)]
    {
        crate::fs_entry::pin_parent_recording(to_abs, created)
    }
    #[cfg(windows)]
    {
        crate::fs_entry::pin_parents_recording(to_abs, true, Some(created))
    }
}

/// The pinned destination parent: one descriptor on unix, the whole handle
/// chain on Windows (see [`crate::fs_entry::pin_dir_chain`]).
#[cfg(unix)]
type PinnedParents = std::fs::File;
#[cfg(windows)]
type PinnedParents = Vec<std::fs::File>;

/// Renames an untracked entry through pinned parents and never replaces an
/// existing destination: a name that appeared after `move_path`'s existence
/// check makes this fail instead of being overwritten, and the source parent is
/// opened without following a link, like the destination's.
fn rename_untracked_noreplace(
    from_abs: &std::path::Path,
    to_abs: &std::path::Path,
    to_parent: &PinnedParents,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = |path: &std::path::Path| {
            path.file_name()
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "Missing entry name")
                })
                .and_then(|name| Ok(std::ffi::CString::new(name.as_bytes())?))
        };
        let from_parent = crate::fs_entry::pin_parent(from_abs, false)?;
        crate::fs_entry::rename_noreplace_at(
            &from_parent,
            &name(from_abs)?,
            to_parent,
            &name(to_abs)?,
        )
    }
    #[cfg(windows)]
    {
        let _ = to_parent;
        crate::fs_entry::rename_noreplace(from_abs, to_abs)
    }
}

/// What [`GitWriter::move_path`] decided to run, handed to its gate before
/// anything moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovePlan {
    /// The source has tracked content: `git mv`, program name included.
    Git { argv: Vec<String> },
    /// Nothing at the source is tracked, so no git command applies; a
    /// filesystem rename, judged as a delete of `from` and a write of `to`.
    Untracked { from: String, to: String },
}

/// What [`GitWriter::delete_path`] removed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub path: String,
    /// Index entries removed with `git rm` (restorable from HEAD).
    pub tracked_removed: usize,
    /// Untracked files removed with `git clean` (not recoverable from git).
    pub untracked_removed: usize,
    /// True when something is still on disk at `path`: ignored files or a
    /// nested repository, which this never deletes.
    pub left_behind: bool,
}

/// How much of the working state a reset discards.
///
/// An enum rather than a passthrough string: no caller can invent a mode, and
/// the write gate is handed a line whose destructiveness it can rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetMode {
    /// Move the branch; keep the index and the working tree.
    Soft,
    /// Move the branch and reset the index; keep the working tree.
    Mixed,
    /// Move the branch and reset the index, keeping local changes that do not
    /// collide. Refuses rather than overwriting.
    Keep,
    /// Move the branch and overwrite the index AND the working tree.
    /// Uncommitted work is destroyed and is not recoverable from git.
    Hard,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Keep => "--keep",
            ResetMode::Hard => "--hard",
        }
    }

    /// True for the mode that destroys uncommitted work. The UI uses this to
    /// decide whether an extra confirmation is owed; it is derived here so the
    /// answer cannot drift from the flag it describes.
    pub fn discards_working_tree(self) -> bool {
        matches!(self, ResetMode::Hard)
    }
}

/// Which way [`GitWriter::apply_patch_to_worktree`] applies its patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchDirection {
    Forward,
    Reverse,
}

/// Where [`GitWriter::set_identity`] writes `user.name` / `user.email`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdentityScope {
    /// This repository's `.git/config` only.
    Repo,
    /// The user's global config, for every repository on this machine.
    Global,
}

impl IdentityScope {
    pub(crate) fn flag(self) -> &'static str {
        match self {
            IdentityScope::Repo => "--local",
            IdentityScope::Global => "--global",
        }
    }
}

/// The identity git would record a commit under, as far as configuration
/// and the environment say. `None` is "not set anywhere git reads".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl GitIdentity {
    pub fn is_complete(&self) -> bool {
        self.name.is_some() && self.email.is_some()
    }
}

/// Opening phrase of the error a commit returns when no identity is set.
/// The UI matches it to offer setting one; nothing else produces it.
pub const IDENTITY_MISSING: &str = "Git does not know who you are";

/// Mode for `git commit --fixup=<target>`, kept as an allowlisted enum so
/// `validate_oid_or_revision` never has to relax its colon check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FixupMode {
    /// Standard `--fixup=<oid>` (`fixup!` commit).
    #[default]
    Standard,
    /// `--fixup=amend:<oid>` (`amend!` commit that folds changes and replaces the target message).
    Amend,
    /// `--fixup=reword:<oid>` (empty `amend!` commit that replaces only the target message).
    Reword,
}

impl FixupMode {
    /// What goes between `--fixup=` and the target commit.
    fn prefix(self) -> &'static str {
        match self {
            Self::Standard => "",
            Self::Amend => "amend:",
            Self::Reword => "reword:",
        }
    }

    /// Parses the optional IPC `fixup_mode` string into an allowlisted [`FixupMode`].
    pub fn parse(raw: Option<&str>) -> Result<Self, CommandError> {
        match raw {
            None => Ok(Self::Standard),
            Some("amend") => Ok(Self::Amend),
            Some("reword") => Ok(Self::Reword),
            Some(other) => Err(format!("Unsupported fixup mode: {other}").into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RebaseActionKind {
    Pick,
    Squash,
    Fixup,
    /// Folds the commit into the previous kept commit and replaces its message (`fixup -C`).
    FixupAmend,
    Drop,
    Reword(String),
    /// Applies the commit and stops there, so it can be amended.
    Edit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebaseStep {
    pub commit_id: String,
    pub action: RebaseActionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RebaseOutcomeStatus {
    Completed,
    /// Stopped with steps left. The branch has not moved; continue, skip and
    /// abort are [`crate::engine::repo_op`]'s, in this run of the app or a
    /// later one.
    Paused,
}

/// How an interactive rebase that ran ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseOutcome {
    pub status: RebaseOutcomeStatus,
    /// What the rebase is stopped in, when it is.
    pub operation: Option<crate::engine::repo_op::RepoOperation>,
    /// What git said, when it stopped for something else than a conflict or an
    /// `edit`: a hook that refused, a commit that came out empty.
    pub detail: Option<String>,
}

/// One commit in `onto..HEAD` eligible for interactive rebase planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseRangeCommit {
    pub id: String,
    pub summary: String,
}

/// Git configuration key enabling opt-in plain-Git provenance trailers
/// (`Waylode-Session`, `Waylode-Actor`) on commits and landings.
///
/// Strictly opt-in and disabled by default so existing commit messages remain
/// unchanged byte for byte unless a repository enables it (`git config
/// waylode.provenanceTrailers true`).
pub const PROVENANCE_TRAILERS_CONFIG_KEY: &str = "waylode.provenanceTrailers";

/// Git configuration key enabling opt-in bidirectional Git notes sync
/// (`refs/notes/gitpulse/sessions` and `refs/notes/gitpulse/verification`)
/// alongside remote fetch and push operations.
///
/// Defaults to `false` when unset so repositories opt in explicitly
/// (`git config waylode.provenanceNotesSync true` or `wl provenance config`).
pub const PROVENANCE_NOTES_SYNC_CONFIG_KEY: &str = "waylode.provenanceNotesSync";

/// Effective provenance configuration flags for a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceConfig {
    pub provenance_trailers: bool,
    pub provenance_notes_sync: bool,
}

/// Direction for [`GitWriter::sync_provenance_notes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotesSyncDirection {
    Fetch,
    Push,
    Both,
}

/// Outcome for a single provenance notes ref during a sync pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesSyncRefOutcome {
    pub notes_ref: String,
    pub fetched: bool,
    pub merged: bool,
    pub pushed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Summary of a provenance notes sync (`fetch`, `push`, or `both`) against a remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesSyncReport {
    pub remote: String,
    pub direction: NotesSyncDirection,
    pub ok: bool,
    pub refs: Vec<NotesSyncRefOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl NotesSyncReport {
    /// Notes that `notes_ref` was not synced, and why.
    fn degrade(&mut self, notes_ref: &str, warning: String) {
        self.ok = false;
        if let Some(outcome) = self.refs.iter_mut().find(|o| o.notes_ref == notes_ref) {
            outcome.warning.get_or_insert_with(|| warning.clone());
        }
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    /// Formats a concise non-fatal warning summary when degraded, or `None` when clean.
    pub fn warning_summary(&self) -> Option<String> {
        if self.warnings.is_empty() {
            return None;
        }
        Some(format!(
            "waylode: provenance notes sync warning (remote '{}'): {}",
            self.remote,
            self.warnings.join("; ")
        ))
    }
}

/// Verified session context for an agent-initiated commit.
///
/// Passed to [`GitWriter::commit_with_session`],
/// [`GitWriter::quick_commit_with_session`], or
/// [`GitWriter::commit_files_with_session`] so Waylode records a deterministic
/// [`SessionEpisodeNote`] under `refs/notes/gitpulse/sessions` immediately
/// after the commit lands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitSessionContext {
    #[serde(alias = "session_id")]
    pub session_id: String,
    #[serde(default, alias = "actor_kind")]
    pub actor_kind: String,
    #[serde(default, alias = "transcript_path")]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

impl CommitSessionContext {
    /// Creates a verified session context for an agent commit.
    pub fn new(session_id: impl Into<String>, actor_kind: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            actor_kind: actor_kind.into(),
            transcript_path: None,
            summary: None,
        }
    }

    /// Converts this context into a recorded [`SessionEpisodeNote`], returning
    /// `None` if `session_id` is empty or whitespace-only.
    pub(crate) fn to_note(&self) -> Option<SessionEpisodeNote> {
        let session_id = self.session_id.trim();
        if session_id.is_empty() {
            return None;
        }
        let actor_kind = self.actor_kind.trim();
        let actor_kind = if actor_kind.is_empty() {
            "agent"
        } else {
            actor_kind
        };
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or_default();
        Some(SessionEpisodeNote {
            session_id: session_id.to_string(),
            actor_kind: actor_kind.to_string(),
            transcript_path: self.transcript_path.clone(),
            created_at,
            summary: self.summary.clone(),
            attribution: Some("recorded".to_string()),
            window_ms: None,
        })
    }
}

/// Returns `true` when the repository explicitly opted in to plain-Git
/// provenance trailers via `git config waylode.provenanceTrailers true`.
///
/// Defaults to `false` when unset, invalid, or unreadable.
pub(crate) fn provenance_trailers_enabled(repo: &Path) -> bool {
    let Ok(run) = git_captured(
        repo,
        &[
            "config",
            "--type=bool",
            "--get",
            PROVENANCE_TRAILERS_CONFIG_KEY,
        ],
    ) else {
        return false;
    };
    run.success
        && String::from_utf8_lossy(&run.stdout)
            .trim()
            .eq_ignore_ascii_case("true")
}

/// Returns `true` when the repository explicitly opted in to bidirectional
/// Git notes sync via `git config waylode.provenanceNotesSync true`.
///
/// Defaults to `false` when unset, invalid, or unreadable.
pub(crate) fn provenance_notes_sync_enabled(repo: &Path) -> bool {
    let Ok(run) = git_captured(
        repo,
        &[
            "config",
            "--type=bool",
            "--get",
            PROVENANCE_NOTES_SYNC_CONFIG_KEY,
        ],
    ) else {
        return false;
    };
    run.success
        && String::from_utf8_lossy(&run.stdout)
            .trim()
            .eq_ignore_ascii_case("true")
}

fn list_configured_remotes(repo: &Path) -> Vec<String> {
    let Ok(run) = git_captured(repo, &["remote"]) else {
        return Vec::new();
    };
    if !run.success {
        return Vec::new();
    }
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// The one configured remote this repository's notes belong to: the branch's
/// upstream remote, else `origin`, else the only one there is.
fn notes_sync_remote(repo: &Path) -> Result<String, CommandError> {
    if let Ok(Some(branch)) = crate::engine::git_reader::head_branch(repo) {
        let key = format!("branch.{branch}.remote");
        if let Ok(run) = git_captured(repo, &["config", "--get", &key]) {
            if run.success {
                let candidate = String::from_utf8_lossy(&run.stdout).trim().to_string();
                if !candidate.is_empty()
                    && crate::engine::remotes::require_configured(repo, &candidate).is_ok()
                {
                    return Ok(candidate);
                }
            }
        }
    }
    let remotes = list_configured_remotes(repo);
    if remotes.iter().any(|r| r == "origin") {
        return Ok("origin".to_string());
    }
    if remotes.len() == 1 {
        return Ok(remotes[0].clone());
    }
    if remotes.is_empty() {
        return Err("No configured remote found for provenance notes sync".into());
    }
    Err(format!(
        "Multiple remotes configured ({}) and none is this branch's upstream or named origin, so \
         it is unknown which one the notes belong to. Set the branch's upstream first",
        remotes.join(", ")
    )
    .into())
}

fn rev_parse_ref(repo: &Path, git_ref: &str) -> Option<String> {
    let run = git_captured(repo, &["rev-parse", "--verify", "--quiet", git_ref]).ok()?;
    if !run.success {
        return None;
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.is_empty() {
        None
    } else {
        Some(oid)
    }
}

/// Asks the command gate about a git command of the notes sync, exactly as it
/// is about to run: the same gate the app's fetch and push pass.
fn judge_notes_command(repo: &Path, args: &[&str]) -> Result<(), CommandError> {
    let mut line = Vec::with_capacity(args.len() + 1);
    line.push("git");
    line.extend_from_slice(args);
    crate::harness::guard_command(&repo.to_string_lossy(), &line)?;
    Ok(())
}

/// Fetches `remote`'s notes and adds them to the local ones, marked as the
/// remote's ([`merge_fetched_notes`]).
fn sync_provenance_notes_fetch_locked(repo: &Path, remote: &str) -> NotesSyncReport {
    let mut report = NotesSyncReport {
        remote: remote.to_string(),
        direction: NotesSyncDirection::Fetch,
        ok: true,
        refs: Vec::with_capacity(PROVENANCE_NOTES_REFS.len()),
        warnings: Vec::new(),
    };
    let fetch_refspec = format!("+refs/notes/gitpulse/*:refs/notes/remotes/{remote}/gitpulse/*");
    // Pruned, so that notes the remote no longer has do not pass for sent. The
    // refspec limits that to these notes; tags are kept whatever the config says.
    let args = [
        "fetch",
        "--prune",
        "--no-prune-tags",
        "--no-tags",
        remote,
        fetch_refspec.as_str(),
    ];
    let fetched = judge_notes_command(repo, &args).and_then(|()| git_text_network(repo, &args));
    if let Err(err) = fetched {
        let msg = format!("failed to fetch provenance notes: {}", err.message());
        report.ok = false;
        report.warnings.push(msg.clone());
        for notes_ref in PROVENANCE_NOTES_REFS {
            report.refs.push(NotesSyncRefOutcome {
                notes_ref: notes_ref.to_string(),
                fetched: false,
                merged: false,
                pushed: false,
                warning: Some(msg.clone()),
            });
        }
        return report;
    }

    for notes_ref in PROVENANCE_NOTES_REFS {
        let tracking_ref = notes_tracking_ref(remote, notes_ref);
        let Some(remote_oid) = rev_parse_ref(repo, &tracking_ref) else {
            report.refs.push(NotesSyncRefOutcome {
                notes_ref: notes_ref.to_string(),
                fetched: false,
                merged: false,
                pushed: false,
                warning: None,
            });
            continue;
        };

        let (merged, warning) = match merge_fetched_notes(repo, notes_ref, &remote_oid) {
            Ok(merged) => (merged, None),
            Err(err) => (
                false,
                Some(format!("failed to merge {notes_ref}: {}", err.message())),
            ),
        };
        if let Some(ref w) = warning {
            report.ok = false;
            report.warnings.push(w.clone());
        }
        report.refs.push(NotesSyncRefOutcome {
            notes_ref: notes_ref.to_string(),
            fetched: true,
            merged,
            pushed: false,
            warning,
        });
    }
    report
}

/// Where the last fetch from `remote` left its copy of `notes_ref`.
fn notes_tracking_ref(remote: &str, notes_ref: &str) -> String {
    let short = notes_ref
        .strip_prefix("refs/notes/gitpulse/")
        .unwrap_or(notes_ref);
    format!("refs/notes/remotes/{remote}/gitpulse/{short}")
}

/// Sends the notes `remote` does not have, on commits it does have, after
/// merging the ones it has.
///
/// What is sent is prepared for it ([`outgoing_notes`]), scanned for secrets
/// like any other push, and pushed by the id that was scanned. A finding keeps
/// that ref back and leaves the branch push that came before it alone: no
/// person was shown it, so nothing can let it through here.
fn sync_provenance_notes_push_locked(repo: &Path, remote: &str) -> NotesSyncReport {
    // Always fetch and merge remote notes before pushing so we never
    // force-push or drop concurrent notes written by teammates or CI.
    let mut report = sync_provenance_notes_fetch_locked(repo, remote);
    report.direction = NotesSyncDirection::Push;

    let mut push_refs: Vec<&str> = Vec::new();
    let mut refspecs: Vec<String> = Vec::new();
    for notes_ref in PROVENANCE_NOTES_REFS {
        // Without the remote's notes merged in, git would refuse this ref.
        if report
            .refs
            .iter()
            .any(|outcome| outcome.notes_ref == notes_ref && outcome.warning.is_some())
        {
            continue;
        }
        let remote_has = rev_parse_ref(repo, &notes_tracking_ref(remote, notes_ref));
        let commit = match outgoing_notes(repo, remote, notes_ref, remote_has.as_deref()) {
            Ok(Some(commit)) => commit,
            Ok(None) => continue,
            Err(err) => {
                let warning = format!("{notes_ref} was not sent: {}", err.message());
                report.degrade(notes_ref, warning);
                continue;
            }
        };
        let refs = PushRefs::Notes {
            commit: &commit,
            remote_has: remote_has.as_deref(),
        };
        if let Err(err) = guard_pushed_secrets(repo, Some(remote), refs, SecretPolicy::Enforce) {
            forget_outgoing_notes(repo, notes_ref);
            let warning = format!("{notes_ref} was not sent: {}", err.message());
            report.degrade(notes_ref, warning);
            continue;
        }
        push_refs.push(notes_ref);
        refspecs.push(format!("{commit}:{notes_ref}"));
    }
    if refspecs.is_empty() {
        return report;
    }

    let mut args: Vec<&str> = Vec::with_capacity(2 + refspecs.len());
    args.push("push");
    args.push(remote);
    args.extend(refspecs.iter().map(String::as_str));

    let sent = judge_notes_command(repo, &args).and_then(|()| git_text_network(repo, &args));
    for notes_ref in &push_refs {
        forget_outgoing_notes(repo, notes_ref);
    }
    match sent {
        Ok(_) => {
            for outcome in &mut report.refs {
                if push_refs.contains(&outcome.notes_ref.as_str()) {
                    outcome.pushed = true;
                }
            }
        }
        Err(err) => {
            let warning = format!("failed to push provenance notes: {}", err.message());
            for notes_ref in push_refs {
                report.degrade(notes_ref, warning.clone());
            }
        }
    }
    report
}

/// The remote a push that names none goes to, as git resolves it.
fn default_push_remote(repo: &Path) -> Option<String> {
    let branch = crate::engine::git_reader::head_branch(repo).ok()??;
    let full = format!("refs/heads/{branch}");
    let args = ["for-each-ref", "--format=%(push:remotename)", full.as_str()];
    let named = git_text(repo, &args).ok()?.trim().to_string();
    (!named.is_empty()).then_some(named)
}

/// The notes sync that goes with an app fetch or push, where the repository
/// opted in. Only with the one remote the repository's notes belong to
/// ([`notes_sync_remote`]), and only when the fetch or push itself went
/// there: notes merged from any other configured remote would count as this
/// repository's own. `went_to` is `None` for a fetch that named no remote.
/// Whatever goes wrong is added to `output`; it never fails the caller.
fn sync_notes_alongside(
    repo: &Path,
    went_to: Option<&str>,
    sync: fn(&Path, &str) -> NotesSyncReport,
    output: &mut String,
) {
    if !provenance_notes_sync_enabled(repo) {
        return;
    }
    let warning = match notes_sync_remote(repo) {
        Ok(home) if went_to.is_some_and(|remote| remote != home) => {
            log::debug!(target: "provenance", "notes are synced with '{home}' only");
            None
        }
        Ok(home) => sync(repo, &home).warning_summary(),
        Err(err) => Some(format!(
            "waylode: provenance notes sync warning: could not resolve remote: {}",
            err.message()
        )),
    };
    if let Some(warning) = warning {
        log::warn!("{warning}");
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&warning);
        output.push('\n');
    }
}

fn sanitize_trailer_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Whether Git reads the last paragraph of `message` as trailers, so that more can join
/// it. The rules are those of `git interpret-trailers`: a space after the colon is not
/// needed, an indented line continues the one before, and a block with a trailer Git
/// writes itself may hold other lines. The first paragraph is the title and never one.
///
/// A line that begins with `comment` is a comment to Git and counts for neither.
fn ends_with_trailers(message: &str, comment: &str) -> bool {
    let lines: Vec<&str> = message.trim_end().lines().map(str::trim_end).collect();
    let Some(blank) = lines.iter().rposition(|line| line.is_empty()) else {
        return false;
    };
    if lines[..blank].iter().all(|line| line.is_empty()) {
        return false;
    }
    let (mut trailers, mut others, mut from_git) = (0, 0, false);
    // Lines that continue nothing yet, or an ordinary line.
    let mut in_trailer = false;
    for line in &lines[blank + 1..] {
        if line.starts_with(comment) {
            in_trailer = false;
            continue;
        }
        if line.starts_with([' ', '\t']) {
            others += usize::from(!in_trailer);
            continue;
        }
        let by_git =
            line.starts_with("Signed-off-by: ") || line.starts_with("(cherry picked from commit ");
        in_trailer = by_git
            || line.split_once(':').is_some_and(|(key, value)| {
                let key = key.trim_end_matches([' ', '\t']);
                !key.is_empty()
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    // Git takes a bare link for a trailer. Nothing is lost by not.
                    && !value.starts_with("//")
            });
        from_git |= by_git;
        trailers += usize::from(in_trailer);
        others += usize::from(!in_trailer);
    }
    trailers > 0 && (others == 0 || (from_git && trailers * 3 >= others))
}

/// What begins a comment in a commit message here: `#`, or what `core.commentChar` or
/// `core.commentString` names, the later of the two.
fn comment_prefix(repo: &Path) -> String {
    let args = [
        "config",
        "-z",
        "--get-regexp",
        "^core\\.comment(char|string)$",
    ];
    git_captured(repo, &args)
        .ok()
        .filter(|run| run.success)
        .and_then(|run| {
            let set = String::from_utf8_lossy(&run.stdout).into_owned();
            let (_, prefix) = set
                .trim_end_matches('\0')
                .rsplit('\0')
                .next()?
                .split_once('\n')?;
            Some(prefix.to_string())
        })
        .filter(|prefix| !prefix.is_empty() && !prefix.eq_ignore_ascii_case("auto"))
        .unwrap_or_else(|| "#".into())
}

/// Appends structured plain-Git provenance trailers (`Waylode-Session`,
/// `Waylode-Actor`) to `message` when `waylode.provenanceTrailers` is enabled
/// in `repo` and `session` carries a non-blank `session_id`.
///
/// When disabled or when `message` is empty (e.g. `commit --amend --no-edit`),
/// returns `message` unchanged byte for byte.
pub(crate) fn apply_provenance_trailers(
    repo: &Path,
    message: &str,
    session: Option<&CommitSessionContext>,
) -> String {
    if message.is_empty() || !provenance_trailers_enabled(repo) {
        return message.to_string();
    }
    apply_provenance_trailers_with_enabled(repo, true, message, session)
}

/// Same as [`apply_provenance_trailers`] using a pre-evaluated
/// `waylode.provenanceTrailers` boolean so batch loops avoid spawning
/// `git config` per commit.
pub(crate) fn apply_provenance_trailers_with_enabled(
    repo: &Path,
    enabled: bool,
    message: &str,
    session: Option<&CommitSessionContext>,
) -> String {
    if !enabled || message.is_empty() {
        return message.to_string();
    }
    let Some(ctx) = session else {
        return message.to_string();
    };
    let session_id = sanitize_trailer_value(&ctx.session_id);
    if session_id.is_empty() {
        return message.to_string();
    }
    let actor_raw = sanitize_trailer_value(&ctx.actor_kind);
    let actor_kind = if actor_raw.is_empty() {
        "agent".to_string()
    } else {
        actor_raw
    };

    let mut to_append = Vec::new();
    let has_session_trailer = message.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(k, _)| k.eq_ignore_ascii_case("Waylode-Session"))
    });
    let has_actor_trailer = message.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(k, _)| k.eq_ignore_ascii_case("Waylode-Actor"))
    });
    if !has_session_trailer {
        to_append.push(format!("Waylode-Session: {session_id}"));
    }
    if !has_actor_trailer {
        to_append.push(format!("Waylode-Actor: {actor_kind}"));
    }
    append_trailers(repo, message, &to_append)
}

/// `message` with `lines` as its last trailers, in the block it already ends with if
/// it has one. Git reads only the last paragraph as trailers.
pub(crate) fn append_trailers(repo: &Path, message: &str, lines: &[String]) -> String {
    if lines.is_empty() {
        return message.to_string();
    }
    let lines = lines.join("\n");
    let trimmed = message.trim_end();
    // Git looks for the trailers above the comments a message ends with.
    let comment = comment_prefix(repo);
    let mut head = trimmed;
    while let Some(line) = head.rfind('\n').map(|end| end + 1) {
        if !head[line..].starts_with(&comment) {
            break;
        }
        head = head[..line].trim_end();
    }
    if ends_with_trailers(head, &comment) {
        format!("{head}\n{lines}{}", &trimmed[head.len()..])
    } else {
        format!("{trimmed}\n\n{lines}")
    }
}

/// Records a deterministic session note for `commit_sha` under the shared
/// repository mutation lock so parallel worktrees do not contend on
/// `refs/notes/gitpulse/sessions.lock`.
pub(crate) fn record_commit_session_note(
    repo: &Path,
    commit_sha: &str,
    session: Option<&CommitSessionContext>,
) -> Result<(), CommandError> {
    let Some(note) = session.and_then(CommitSessionContext::to_note) else {
        return Ok(());
    };
    let repo_str = repo.to_string_lossy();
    let _repo_lock = repo_mutation_lock(repo);
    let _guard = _repo_lock.lock()?;
    write_session_note(&repo_str, commit_sha, &note)
}

/// What one commit was asked to add to git's own configuration. The default
/// adds nothing: `commit.gpgSign` decides whether the commit is signed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommitOptions {
    /// Adds a `Signed-off-by` trailer with the committer's identity.
    pub signoff: bool,
    /// Signs (`true`) or does not sign (`false`) whatever `commit.gpgSign` says.
    pub sign: Option<bool>,
}

/// Supported archive output formats for [`GitWriter::export_archive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

impl ArchiveFormat {
    /// Format name passed to `git archive --format=<format>`.
    pub fn git_format(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::TarGz => "tar.gz",
        }
    }

    /// Canonical file extension (without leading dot).
    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::TarGz => "tar.gz",
        }
    }

    /// Derives the archive format from a chosen destination path, defaulting to
    /// [`ArchiveFormat::Zip`] when the extension is unrecognized or absent.
    pub fn from_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            ArchiveFormat::TarGz
        } else {
            ArchiveFormat::Zip
        }
    }
}

/// Longest sanitized top-level archive folder prefix, in characters.
const MAX_ARCHIVE_PREFIX_CHARS: usize = 120;

/// Timeout for `git archive` invocations (large repositories can take longer
/// than `DEFAULT_TIMEOUT` to compress).
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(120);

/// Sanitizes an archive `--prefix=<name>/` folder name so it contains no path
/// separators, colons, NUL bytes, or control characters, is never hidden or
/// empty, and stays within a bounded length.
pub fn sanitize_archive_prefix(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            '\0' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    let bounded: String = trimmed.chars().take(MAX_ARCHIVE_PREFIX_CHARS).collect();
    let final_stem = bounded.trim().trim_end_matches('.').trim();
    if final_stem.is_empty() {
        "archive".to_owned()
    } else {
        final_stem.to_owned()
    }
}

pub struct GitWriter;

impl GitWriter {
    /// Exports a repository revision (`rev` — commit SHA, branch, or tag) as a
    /// `.zip` or `.tar.gz` archive via `git archive`, honoring `.gitattributes`
    /// `export-ignore` rules.
    ///
    /// Writes to a unique temporary file in the destination parent directory
    /// and renames it atomically onto `output_path` so no partial archive is
    /// ever left behind on failure.
    pub fn export_archive(
        repo_path: &str,
        rev: &str,
        output_path: &Path,
        format: ArchiveFormat,
        prefix: &str,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid_or_revision(rev)?;

        let file_name = output_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && !n.contains('\0') && !n.chars().any(|c| c.is_control()))
            .ok_or_else(|| CommandError::from("Invalid archive destination path"))?;

        if output_path.is_dir() {
            return Err(CommandError::from(format!(
                "{file_name} is a folder, so it can't be replaced by an archive."
            )));
        }

        let parent = output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                CommandError::from(format!("The folder chosen for {file_name} does not exist."))
            })?;
        if !parent.exists() {
            return Err(CommandError::from(format!(
                "The folder chosen for {file_name} no longer exists."
            )));
        }
        if !parent.is_dir() {
            return Err(CommandError::from(format!(
                "The destination parent for {file_name} is not a folder."
            )));
        }

        let clean_prefix = sanitize_archive_prefix(prefix);
        let prefix_arg = format!("--prefix={clean_prefix}/");
        let format_arg = format!("--format={}", format.git_format());

        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
        let temp_path = parent.join(temp_name);
        let temp_str = temp_path
            .to_str()
            .ok_or_else(|| CommandError::from("Archive destination path must be valid UTF-8"))?;
        let output_arg = format!("--output={temp_str}");

        let args = [
            "archive",
            format_arg.as_str(),
            prefix_arg.as_str(),
            output_arg.as_str(),
            rev,
            "--",
        ];

        if let Err(err) = git_with_timeout(&repo, &args, ARCHIVE_TIMEOUT) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }

        if let Err(err) = std::fs::rename(&temp_path, output_path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(CommandError::from(format!(
                "Could not finalize archive {file_name}: {err}"
            )));
        }

        Ok(())
    }

    /// Materializes `Waylode-Session` / `Waylode-Actor` commit trailers into
    /// local `refs/notes/gitpulse/sessions` notes under [`repo_mutation_lock`].
    pub fn hydrate_trailer_session_notes(
        repo_path: &str,
        max_commits: Option<usize>,
    ) -> Result<crate::engine::provenance::TrailerHydrationReport, CommandError> {
        crate::engine::provenance::hydrate_trailer_session_notes(repo_path, max_commits)
    }

    /// Git's argv for `notes add -f -F - <oid>`, or for the removal when `note`
    /// is blank. Shared by the command gate and [`Self::set_commit_note`], so
    /// the judged line is always the line that executes.
    pub fn set_commit_note_argv(commit_id: &str, note: &str) -> Result<Vec<String>, CommandError> {
        if note.trim().is_empty() {
            return Self::remove_commit_note_argv(commit_id);
        }
        validate_oid(commit_id)?;
        Ok(vec![
            "git".into(),
            "notes".into(),
            "add".into(),
            "-f".into(),
            "-F".into(),
            "-".into(),
            commit_id.into(),
        ])
    }

    /// Git's argv for `notes remove --ignore-missing <oid>`, validated like
    /// [`Self::set_commit_note_argv`].
    pub fn remove_commit_note_argv(commit_id: &str) -> Result<Vec<String>, CommandError> {
        validate_oid(commit_id)?;
        Ok(vec![
            "git".into(),
            "notes".into(),
            "remove".into(),
            "--ignore-missing".into(),
            commit_id.into(),
        ])
    }

    /// Writes or replaces a plain Git commit note on `commit_id` in the default
    /// notes ref (`refs/notes/commits`, or `core.notesRef` when configured).
    ///
    /// Passes the note body over stdin (`git notes add -f -F - <oid>`) so large
    /// or multi-line notes never hit command-line argument limits, and omits
    /// `--ref` so internal `refs/notes/gitpulse/*` provenance notes remain
    /// untouched. Empty or whitespace-only text removes any existing note
    /// instead of storing a blank note.
    pub fn set_commit_note(
        repo_path: &str,
        commit_id: &str,
        note: &str,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid(commit_id)?;
        let repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = repo_lock.lock()?;
        let argv = Self::set_commit_note_argv(commit_id, note)?;
        let args = &Self::argv_refs(&argv)[1..];
        if note.trim().is_empty() {
            let run = git_captured(&repo, args)?;
            if !run.success {
                let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    format!("git notes remove failed for {commit_id}")
                } else {
                    stderr
                }
                .into());
            }
            return Ok(());
        }
        let run = git_captured_with_stdin(&repo, args, note.as_bytes())?;
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git notes add failed for {commit_id}")
            } else {
                stderr
            }
            .into());
        }
        Ok(())
    }

    /// Removes the plain Git commit note on `commit_id` from the default notes
    /// ref (`refs/notes/commits`, or `core.notesRef` when configured).
    ///
    /// Uses `--ignore-missing` so removing a note from a commit that has none
    /// succeeds idempotently, and omits `--ref` so internal
    /// `refs/notes/gitpulse/*` provenance notes remain untouched.
    pub fn remove_commit_note(repo_path: &str, commit_id: &str) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid(commit_id)?;
        let repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = repo_lock.lock()?;
        let argv = Self::remove_commit_note_argv(commit_id)?;
        let run = git_captured(&repo, &Self::argv_refs(&argv)[1..])?;
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git notes remove failed for {commit_id}")
            } else {
                stderr
            }
            .into());
        }
        Ok(())
    }

    pub fn stage_file(repo_path: &str, file_path: &str) -> Result<(), CommandError> {
        Self::change_index_with(repo_path, &[file_path.into()], IndexAction::Stage, |_| {
            Ok(())
        })
        .map(|_| ())
    }

    /// Stages many files in a bounded number of git processes and reports each
    /// file's own outcome, in the order given, judging every planned
    /// `git add -- :(literal)<path>...` chunk through `judge` before running
    /// git.
    ///
    /// Why this takes `judge`: callers that stage user- or agent-supplied paths
    /// must route the full literal-pathspec argv through the policy gate before
    /// any `git add` process runs. A policy refusal from `judge` fails the
    /// batch closed immediately — it never triggers `.gitignore` filtering or
    /// binary-halving retries that could stage allowed siblings or re-invoke
    /// staging on sub-batches — and aborts any remaining batches.
    ///
    /// One `git add` (paths on stdin, literal pathspecs) per
    /// [`STAGE_BATCH_PATHS`] files (plus one per 128 files whose names are not
    /// ASCII, see [`Self::change_index_with`]), so a 5,000-file rewrite costs two
    /// processes where [`Self::stage_file`] in a loop cost 5,000.
    ///
    /// Contract of one ASCII stdin batch: `git add` is all-or-nothing over its
    /// pathspec set (a vanished path is fatal before anything is staged), with
    /// one exception: an ignored path makes it exit 1 *after* staging every
    /// other path. A failed group is therefore attributed in two steps. Ignored
    /// paths are named exactly (`git check-ignore`) and the rest re-staged,
    /// outside any budget. What remains is halved: a vanished file is isolated
    /// in about `log2(batch)` extra processes and every other file in the batch
    /// is still staged. The halving is bounded by [`STAGE_SPLIT_BUDGET`]; past
    /// it, the files still ungrouped each carry the batch's error, which is true
    /// of them (a vanished path staged none of the group) but does not say which
    /// file caused it.
    ///
    /// A selection that mixes ASCII and non-ASCII names runs more than one git
    /// process (stdin first, then argument chunks), so it can be partly
    /// applied when a later one fails; the error says so. A lock held by
    /// someone else is not a per-file fault, so it is never halved: the whole
    /// group reports it after one bounded retry.
    pub fn stage_files_attributed_with<J, V>(
        repo_path: &str,
        files: &[String],
        mut judge: J,
    ) -> Vec<Result<(), CommandError>>
    where
        J: FnMut(&[&str]) -> Result<V, CommandError>,
    {
        let mut outcomes: Vec<Result<(), CommandError>> = vec![Ok(()); files.len()];
        let mut split_budget = STAGE_SPLIT_BUDGET;
        let mut offset = 0;
        while offset < files.len() {
            let end = (offset + STAGE_BATCH_PATHS).min(files.len());
            if let Some(denial) = Self::stage_group(
                repo_path,
                &files[offset..end],
                &mut outcomes[offset..end],
                &mut split_budget,
                &mut judge,
            ) {
                for outcome in &mut outcomes[end..] {
                    *outcome = Err(denial.clone());
                }
                break;
            }
            offset = end;
        }
        outcomes
    }

    /// Test-only ungated wrapper around [`Self::stage_files_attributed_with`].
    #[cfg(test)]
    pub fn stage_files_attributed(
        repo_path: &str,
        files: &[String],
    ) -> Vec<Result<(), CommandError>> {
        Self::stage_files_attributed_with(repo_path, files, |_| Ok(()))
    }

    /// Which of `files` git would refuse to add because a `.gitignore` rule
    /// ignores them (tracked paths never are). Empty when none is, or when
    /// git could not answer: the caller then falls back to halving.
    fn ignored_among(repo_path: &str, files: &[String]) -> HashSet<String> {
        let Ok(repo) = validate_repo(repo_path) else {
            return HashSet::new();
        };
        let mut input = Vec::new();
        for file in files {
            input.extend_from_slice(file.as_bytes());
            input.push(0);
        }
        match git_with_stdin(&repo, &["check-ignore", "-z", "--stdin"], &input) {
            Ok(out) => String::from_utf8_lossy(&out)
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(String::from)
                .collect(),
            Err(_) => HashSet::new(),
        }
    }

    fn stage_group<J, V>(
        repo_path: &str,
        files: &[String],
        outcomes: &mut [Result<(), CommandError>],
        split_budget: &mut usize,
        judge: &mut J,
    ) -> Option<CommandError>
    where
        J: FnMut(&[&str]) -> Result<V, CommandError>,
    {
        if files.is_empty() {
            return None;
        }
        let mut gate_denied = false;
        let error =
            match Self::change_index_with(repo_path, files, IndexAction::Stage, |argv| match judge(
                argv,
            ) {
                Ok(verdict) => Ok(verdict),
                Err(err) => {
                    gate_denied = true;
                    Err(err)
                }
            }) {
                Ok(_) => return None,
                Err(error) => error,
            };
        if gate_denied {
            for outcome in outcomes {
                *outcome = Err(error.clone());
            }
            return Some(error);
        }
        // `git add` exits 1 for an ignored path yet stages every other path in
        // the set, so a batch that failed is not always untouched. Ignored
        // paths are named exactly, outside the halving budget, and the rest are
        // staged again (a no-op for what git already took).
        if files.len() > 1 && !is_transient_git_lock_error(error.message()) {
            let ignored = Self::ignored_among(repo_path, files);
            if !ignored.is_empty() && ignored.len() < files.len() {
                let mut rest = Vec::new();
                let mut rest_slots = Vec::new();
                for (index, file) in files.iter().enumerate() {
                    if ignored.contains(file) {
                        outcomes[index] = Err(format!(
                            "Index update failed for the 1 selected paths: {file} is ignored by a .gitignore file; stage it with force to track it."
                        )
                        .into());
                    } else {
                        rest.push(file.clone());
                        rest_slots.push(index);
                    }
                }
                let mut rest_outcomes = vec![Ok(()); rest.len()];
                let denial =
                    Self::stage_group(repo_path, &rest, &mut rest_outcomes, split_budget, judge);
                for (slot, outcome) in rest_slots.into_iter().zip(rest_outcomes) {
                    outcomes[slot] = outcome;
                }
                return denial;
            }
        }
        if files.len() > 1 && !is_transient_git_lock_error(error.message()) && *split_budget > 0 {
            *split_budget -= 1;
            let (left_files, right_files) = files.split_at(files.len() / 2);
            let (left, right) = outcomes.split_at_mut(left_files.len());
            if let Some(denial) =
                Self::stage_group(repo_path, left_files, left, split_budget, judge)
            {
                for outcome in right {
                    *outcome = Err(denial.clone());
                }
                return Some(denial);
            }
            return Self::stage_group(repo_path, right_files, right, split_budget, judge);
        }
        let error = if files.len() > 1 {
            error.wrap(|error| {
                format!(
                    "{error} (one batch of {} paths; not attributed to a single path)",
                    files.len()
                )
            })
        } else {
            error
        };
        for outcome in outcomes {
            *outcome = Err(error.clone());
        }
        None
    }

    pub fn unstage_file(repo_path: &str, file_path: &str) -> Result<(), CommandError> {
        Self::change_index_with(repo_path, &[file_path.into()], IndexAction::Unstage, |_| {
            Ok(())
        })
        .map(|_| ())
    }

    /// One native request and lock for a selection. All paths and all policy
    /// verdicts are checked before the write, then one git process applies the
    /// whole selection (paths on stdin, so no command-length limit applies).
    /// Paths with a non-ASCII character are the exception: they go as
    /// arguments, in chunks, because git does not precompose a pathspec it
    /// reads from stdin (see the comment at the write). A Git failure is
    /// reported, never presented as success.
    pub fn change_index_with<J, V>(
        repo_path: &str,
        files: &[String],
        action: IndexAction,
        mut judge: J,
    ) -> Result<(Vec<V>, usize), CommandError>
    where
        J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
    {
        let repo = validate_repo(repo_path)?;
        let paths = literal_paths(&repo, files)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let prefix = action.argv();
        let plans = index_chunks(&prefix, &paths);
        let mut verdicts = Vec::with_capacity(plans.len());
        for plan in &plans {
            let args: Vec<&str> = plan.iter().map(String::as_str).collect();
            verdicts.push(judge(&GateArgv::plain_line(&args))?);
        }
        // One process for every ASCII path, paths on stdin NUL-separated: git
        // applies the pathspec set to the index under one lock, so a failure
        // leaves nothing half-applied, except that an ignored path exits 1
        // after the other paths were staged (the chunked form ran a process per
        // 128 paths and could stop partway). The non-ASCII paths below run
        // after it in further processes, so a selection mixing both can be
        // partly applied. The judged lines above name the same pathspecs; only
        // the transport differs.
        //
        // A path with a non-ASCII character does not go this way. On macOS git
        // precomposes a pathspec it is handed as an argument but not one it
        // reads from a file, so a decomposed (NFD) spelling given on stdin
        // matches nothing and `git add` still exits 0: a silent no-op that
        // would read as staged. Those paths take the argument form, in the
        // bounded chunks the judge was shown.
        let (plain, accented): (Vec<&String>, Vec<&String>) =
            paths.iter().partition(|path| path.is_ascii());
        // The ASCII paths are applied before the others, and each argument
        // chunk before the next, so a failure after a first process succeeded
        // leaves that part applied; the message says so rather than reading
        // as all-or-nothing.
        let applied = std::cell::Cell::new(false);
        let failed = |error: CommandError| {
            let partly = if applied.get() {
                " The selection was partly applied before this failure."
            } else {
                ""
            };
            error.wrap(|error| {
                format!(
                    "Index update failed for the {} selected paths: {error}.{partly} Refresh to review the current index.",
                    paths.len()
                )
            })
        };
        if !plain.is_empty() {
            let mut input = Vec::new();
            for path in &plain {
                input.extend_from_slice(path.as_bytes());
                input.push(0);
            }
            let mut args: Vec<&str> = prefix[1..prefix.len() - 1]
                .iter()
                .map(String::as_str)
                .collect();
            args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
            git_with_stdin(&repo, &args, &input).map_err(failed)?;
            applied.set(true);
        }
        let accented: Vec<String> = accented.into_iter().cloned().collect();
        for chunk in index_chunks(&prefix, &accented) {
            if chunk.len() > prefix.len() {
                let args: Vec<&str> = chunk.iter().skip(1).map(String::as_str).collect();
                git_text(&repo, &args).map_err(failed)?;
                applied.set(true);
            }
        }
        let completed = paths.len();
        Ok((verdicts, completed))
    }

    /// Sets the index's executable bit (`100755` when `executable` is `true`,
    /// `100644` when `false`) for each tracked path, leaving the staged content
    /// as it is.
    ///
    /// Each entry is rewritten with its own object id, as
    /// `git update-index --cacheinfo <mode>,<oid>,<path>`. `--chmod` is not
    /// used: it refreshes the entry from the working tree first, so it would
    /// also stage every unstaged edit in the file. Every line is judged before
    /// the first write under [`worktree_mutation_lock`].
    pub fn set_executable_mode_with<J, V>(
        repo_path: &str,
        files: &[String],
        executable: bool,
        mut judge: J,
    ) -> Result<(Vec<V>, usize), CommandError>
    where
        J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
    {
        let repo = validate_repo(repo_path)?;
        let paths = plain_index_paths(&repo, files)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let mode = if executable { "100755" } else { "100644" };
        let mut plans: Vec<[String; 4]> = Vec::with_capacity(paths.len());
        for path in &paths {
            let oid = Self::staged_regular_file(&repo, path)?;
            plans.push([
                "git".to_string(),
                "update-index".to_string(),
                "--cacheinfo".to_string(),
                format!("{mode},{oid},{path}"),
            ]);
        }
        let mut verdicts = Vec::with_capacity(plans.len());
        for plan in &plans {
            let args: Vec<&str> = plan.iter().map(String::as_str).collect();
            verdicts.push(judge(&GateArgv::plain_line(&args))?);
        }
        for (done, plan) in plans.iter().enumerate() {
            let args: Vec<&str> = plan.iter().skip(1).map(String::as_str).collect();
            git_text(&repo, &args).map_err(|error| {
                error.wrap(|error| {
                    format!(
                        "Executable mode update failed for {} after {done} of {} selected paths: {error}",
                        paths[done],
                        paths.len()
                    )
                })
            })?;
        }
        Ok((verdicts, paths.len()))
    }

    /// The object id the index holds for the regular file at `path`.
    fn staged_regular_file(repo: &Path, path: &str) -> Result<String, CommandError> {
        let spec = format!(":(literal){path}");
        let listed = git_text(repo, &["ls-files", "--stage", "-z", "--", spec.as_str()])?;
        let entries: Vec<&str> = listed
            .split('\0')
            .filter_map(|record| record.split_once('\t'))
            .filter(|(_, name)| *name == path)
            .map(|(meta, _)| meta)
            .collect();
        let [entry] = entries.as_slice() else {
            return Err(format!(
                "Executable mode update failed: {path} is not a file tracked in Git, or is in conflict."
            )
            .into());
        };
        let mut fields = entry.split(' ');
        match (fields.next(), fields.next(), fields.next()) {
            (Some("100644" | "100755"), Some(oid), Some("0")) => Ok(oid.to_string()),
            _ => Err(format!(
                "Executable mode update failed: {path} is not a regular file tracked in Git, or is in conflict."
            )
            .into()),
        }
    }

    /// Sets or clears `--assume-unchanged` or `--skip-worktree` on tracked
    /// files under the worktree mutation lock.
    ///
    /// Paths are validated through [`plain_index_paths`] (selection count,
    /// sandbox containment, byte caps, and deduplication) and passed as they
    /// are, because `git update-index` takes literal file paths after `--`
    /// rather than pathspecs. Every bounded chunk is
    /// evaluated by `judge` before any mutation runs, and a failure after an
    /// earlier chunk succeeded explicitly reports partial application.
    pub fn set_index_flag_with<J, V>(
        repo_path: &str,
        files: &[String],
        action: IndexFlagAction,
        mut judge: J,
    ) -> Result<(Vec<V>, usize), CommandError>
    where
        J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
    {
        let repo = validate_repo(repo_path)?;
        let plain_paths = plain_index_paths(&repo, files)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let prefix = action.argv();
        let plans = index_chunks(&prefix, &plain_paths);
        let mut verdicts = Vec::with_capacity(plans.len());
        for plan in &plans {
            let args: Vec<&str> = plan.iter().map(String::as_str).collect();
            verdicts.push(judge(&GateArgv::plain_line(&args))?);
        }
        let mut applied_paths = 0usize;
        for plan in &plans {
            if plan.len() <= prefix.len() {
                continue;
            }
            let chunk_count = plan.len() - prefix.len();
            let args: Vec<&str> = plan.iter().skip(1).map(String::as_str).collect();
            git_text(&repo, &args).map_err(|error| {
                let partly = if applied_paths > 0 {
                    format!(
                        " The flag change was partly applied to {applied_paths} of {} selected paths before this failure.",
                        plain_paths.len()
                    )
                } else {
                    String::new()
                };
                error.wrap(|error| {
                    format!(
                        "Index flag update failed for the {} selected paths: {error}.{partly} Refresh to review the current index.",
                        plain_paths.len()
                    )
                })
            })?;
            applied_paths += chunk_count;
        }
        Ok((verdicts, plain_paths.len()))
    }

    /// Moves or renames a file or directory, tracked or not, under one
    /// mutation-lock acquisition.
    ///
    /// The one rename path: the file tree and the doc-vault rename both come
    /// here. Whether git knows the source is decided *inside* the lock and
    /// handed to `gate` as a [`MovePlan`] before anything moves, so the line
    /// judged is the operation that runs. A source with tracked content moves
    /// with `git mv`, which stages the rename (a directory moves whole,
    /// untracked files inside it included); a purely untracked source has no
    /// git command and moves with a filesystem rename. `git mv` takes path
    /// arguments, not pathspecs, so `:(literal)` cannot be used here the way
    /// `git add` can.
    pub fn move_path(
        repo_path: &str,
        from: &str,
        to: &str,
        gate: impl FnOnce(&MovePlan) -> Result<(), CommandError>,
    ) -> Result<MovePlan, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let from = from.trim_end_matches('/');
        let to = to.trim_end_matches('/');
        if from.is_empty() || to.is_empty() {
            return Err("Source and destination must name a path inside the repository".into());
        }
        if from == to {
            return Err("Source and destination are the same path".into());
        }
        if to.starts_with(&format!("{from}/")) {
            return Err(format!("Cannot move {from} into itself").into());
        }
        let from_abs = crate::engine::git_cli::sandbox_join_write_entry(&repo, from)?;
        let to_abs = crate::engine::git_cli::sandbox_join_write_entry(&repo, to)?;
        if std::fs::symlink_metadata(&from_abs).is_err() {
            return Err(format!("{from} does not exist").into());
        }
        if std::fs::symlink_metadata(&to_abs).is_ok() {
            return Err(format!("destination already exists: {to}").into());
        }
        crate::engine::git_cli::refuse_nested_gitdir_below(&from_abs, from)?;
        // Git refuses a symlinked `.gitmodules`; a rename is the one write
        // here that can create one.
        let source_is_link =
            std::fs::symlink_metadata(&from_abs).is_ok_and(|meta| meta.file_type().is_symlink());
        if source_is_link
            && to_abs
                .file_name()
                .is_some_and(crate::engine::git_cli::is_gitmodules_component)
        {
            return Err(format!(
                "A symlink cannot be moved to {to}: git refuses a symlinked .gitmodules"
            )
            .into());
        }
        let plan = if Self::tracked_count(&repo, from)? > 0 {
            MovePlan::Git {
                argv: ["git", "mv", "--", from, to].map(String::from).to_vec(),
            }
        } else {
            MovePlan::Untracked {
                from: from.to_string(),
                to: to.to_string(),
            }
        };
        gate(&plan)?;
        // `git mv` into a missing folder fails, so the folder must exist
        // first. Which levels this call creates is recorded so a failure
        // removes exactly those, and never a folder that was already there.
        let mut created: Vec<std::path::PathBuf> = Vec::new();
        let moved = (|| -> Result<(), CommandError> {
            let to_parent = create_destination_parents(&to_abs, &mut created)
                .map_err(|e| format!("Failed to create destination parent: {e}"))?;
            match &plan {
                MovePlan::Git { argv } => {
                    let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
                    git_text(&repo, &args)?;
                }
                MovePlan::Untracked { .. } => {
                    rename_untracked_noreplace(&from_abs, &to_abs, &to_parent)
                        .map_err(|e| format!("Failed to move {from} to {to}: {e}"))?;
                }
            }
            Ok(())
        })();
        if let Err(error) = moved {
            // Deepest first, plain `remove_dir`: it refuses a non-empty
            // folder and does not follow a symlink, so anything that appeared
            // there meanwhile survives.
            for dir in created.iter().rev() {
                if std::fs::remove_dir(dir).is_err() {
                    break;
                }
            }
            return Err(error);
        }
        Ok(plan)
    }

    /// Deletes a file or directory from the working tree, under one
    /// mutation-lock acquisition.
    ///
    /// Tracked content goes with `git rm -r`, which stages the deletion (so a
    /// commit can still restore it) and refuses — removing nothing — when a
    /// file has changes the index or HEAD does not hold. Untracked content
    /// goes with `git clean -f -d`, which leaves ignored files and nested
    /// repositories alone; whatever is left is reported, not swept with a
    /// recursive filesystem delete. Every command is handed to `gate` before
    /// the first one runs.
    ///
    /// `clean` runs first, while the tracked `.gitignore` files inside the path
    /// are still there: after `git rm` had taken one away, `clean` removed the
    /// files it had ignored. A dry run of the `rm` goes before both, so a file
    /// with changes still refuses the whole delete with nothing removed.
    pub fn delete_path(
        repo_path: &str,
        path: &str,
        gate: impl FnOnce(&[HostCommand]) -> Result<(), CommandError>,
    ) -> Result<DeleteOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let path = path.trim_end_matches('/');
        // The repository root, in any spelling, is refused by the same check
        // that resolves the target (`./.` and `.//` used to slip past a
        // comparison with `.` and reach `git rm -r`).
        let abs = crate::engine::git_cli::sandbox_join_write_entry(&repo, path)?;
        if std::fs::symlink_metadata(&abs).is_err() {
            return Err(format!("{path} does not exist").into());
        }
        crate::engine::git_cli::refuse_nested_gitdir_below(&abs, path)?;
        let spec = literal_paths(&repo, &[path.to_string()])?.remove(0);
        let tracked = Self::tracked_count(&repo, path)?;
        let untracked = Self::untracked_count(&repo, &spec)?;
        let mut plan: Vec<HostCommand> = Vec::new();
        if untracked > 0 {
            plan.push(HostCommand::git(["clean", "-f", "-d", "-q", "--"]).pathspec(&spec));
        }
        if tracked > 0 {
            plan.push(HostCommand::git(["rm", "-r", "-q", "--"]).pathspec(&spec));
        }
        if plan.is_empty() {
            return Err(format!(
                "{path} holds only ignored files or nested repositories; Waylode does not delete those"
            ).into());
        }
        gate(&plan)?;
        if tracked > 0 && untracked > 0 {
            git_text(&repo, &["rm", "-r", "-n", "-q", "--", spec.as_str()])?;
        }
        for (index, argv) in plan.iter().enumerate() {
            let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
            git_text(&repo, &args).map_err(|error| {
                if index == 0 {
                    error
                } else {
                    error.wrap(|error| {
                        format!("The untracked files were removed, but removing the tracked ones failed: {error}")
                    })
                }
            })?;
        }
        Ok(DeleteOutcome {
            path: path.to_string(),
            tracked_removed: tracked,
            untracked_removed: untracked,
            left_behind: std::fs::symlink_metadata(&abs).is_ok(),
        })
    }

    /// Index entries at or under `path` (a file, or a directory's contents).
    fn tracked_count(repo: &Path, path: &str) -> Result<usize, CommandError> {
        let spec = literal_paths(repo, &[path.to_string()])?.remove(0);
        let listed = git_text(repo, &["ls-files", "-z", "--", spec.as_str()])?;
        Ok(listed.split('\0').filter(|entry| !entry.is_empty()).count())
    }

    /// Untracked, non-ignored files at or under `spec` — exactly what
    /// `git clean -f -d` (without `-x`) would remove.
    fn untracked_count(repo: &Path, spec: &str) -> Result<usize, CommandError> {
        let listed = git_text(
            repo,
            &[
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
                spec,
            ],
        )?;
        Ok(listed.split('\0').filter(|entry| !entry.is_empty()).count())
    }

    /// True when `email` is an address that exists so a fixture can commit in a
    /// throwaway repository — reserved DNS names (`.test`, `.invalid`,
    /// `example.com`) and the local fixture addresses this repo actually uses —
    /// or is not an address at all: empty, without an `@`, with nothing on
    /// either side of its last `@`, or longer than the 254 characters an SMTP
    /// path allows (in bytes). Neither kind is a person, so both are refused rather than
    /// recorded. Case and surrounding space are ignored.
    ///
    /// `is_fixture_email` in `.githooks/lib/fixture-identity.sh` is the same
    /// rule for the commit, merge and push hooks; both are tested against
    /// `.githooks/lib/fixture-identity.cases`. A checkout of this project
    /// refuses these on commit; a fixture repository does not, because it has
    /// no `.githooks/pre-commit`.
    pub(crate) fn is_fixture_author_email(email: &str) -> bool {
        // Bytes and ASCII case, as the shell rule counts and folds them: the
        // reserved names are ASCII, and an SMTP path's limit is in octets.
        let email = email
            .trim_matches(|c: char| c.is_ascii_whitespace())
            .to_ascii_lowercase();
        if email.len() > 254 {
            return true;
        }
        let Some((local, domain)) = email.rsplit_once('@') else {
            return true;
        };
        if local.is_empty() || domain.is_empty() {
            return true;
        }
        domain == "test"
            || domain.ends_with(".test")
            || domain == "invalid"
            || domain.ends_with(".invalid")
            || domain == "example"
            || domain.ends_with(".example")
            || domain == "example.com"
            || domain == "example.org"
            || domain == "example.net"
            || matches!(
                email.as_str(),
                "gitpulse@test.local" | "test@gitpulse.local" | "t@t" | "t@e.com" | "test@test.com"
            )
    }

    fn email_from_ident(ident: &str) -> Result<String, CommandError> {
        let start = ident
            .rfind('<')
            .ok_or_else(|| format!("could not read an email from git identity: {ident}"))?;
        let rest = &ident[start + 1..];
        let end = rest
            .find('>')
            .ok_or_else(|| format!("could not read an email from git identity: {ident}"))?;
        let email = rest[..end].trim();
        if email.is_empty() || !email.contains('@') {
            return Err(format!("could not read an email from git identity: {ident}").into());
        }
        Ok(email.to_string())
    }

    fn fixture_identity_refusal(role: &str, email: &str) -> String {
        format!(
            "refusing to record the {role} as <{email}>. \
That address is a test fixture. This checkout's git identity was overwritten with it, \
so the commit would be attributed to the fixture. \
Unset the local override with `git config --local --unset-all user.name` and \
`git config --local --unset-all user.email`, and unset GIT_AUTHOR_* / GIT_COMMITTER_* if they are set."
        )
    }

    fn refuse_email(role: &str, email: &str) -> Result<(), CommandError> {
        if Self::is_fixture_author_email(email) {
            Err(Self::fixture_identity_refusal(role, email.trim()).into())
        } else {
            Ok(())
        }
    }

    /// This checkout ships `.githooks/pre-commit` specifically so a fixture
    /// identity cannot be recorded. Other repositories, including the temp
    /// repos the suite commits in, do not carry that file and are left alone.
    fn guards_fixture_identity(repo: &Path) -> bool {
        repo.join(".githooks/pre-commit").is_file()
    }

    pub(crate) fn refuse_fixture_identity(repo: &Path, amend: bool) -> Result<(), CommandError> {
        if !Self::guards_fixture_identity(repo) {
            return Ok(());
        }
        // An amend keeps the existing author unless --reset-author is passed,
        // and this writer never passes it. `git var` outside the hook reports
        // the configured identity, not the author the amend will preserve.
        if amend {
            let existing = git_text(repo, &["log", "-1", "--format=%ae"])?;
            Self::refuse_email("author", existing.trim())?;
        }
        let author = git_text(repo, &["var", "GIT_AUTHOR_IDENT"])?;
        let committer = git_text(repo, &["var", "GIT_COMMITTER_IDENT"])?;
        Self::refuse_email("author", &Self::email_from_ident(author.trim())?)?;
        Self::refuse_email("committer", &Self::email_from_ident(committer.trim())?)?;
        Ok(())
    }

    /// Reads `name` from git's effective configuration: `Some` when set,
    /// `None` when git says it is unset (exit 1), an error when the read
    /// itself failed, so an unreadable config never passes as "unset".
    fn config_value(repo: &Path, name: &str) -> Result<Option<String>, CommandError> {
        Ok(config_get_exact(repo, name)?.filter(|value| !value.is_empty()))
    }

    /// The identity a commit in `repo` would be recorded under, resolved as
    /// `git var GIT_AUTHOR_IDENT` resolves it (git 2.54, probed case by case):
    /// the name is `GIT_AUTHOR_NAME`, then `author.name`, then `user.name`; the
    /// address is `GIT_AUTHOR_EMAIL`, then `author.email`, then `user.email`,
    /// then `EMAIL`. Each field is honoured on its own. An empty `author.*`
    /// falls through to `user.*`; an empty `user.email` is final (`<>`), and
    /// `EMAIL` is read only when `user.email` is absent.
    ///
    /// A `GIT_AUTHOR_*` variable that is set outranks everything even when it
    /// is blank, and git does not fall back from it: a blank name is refused
    /// ("empty ident name not allowed"), reported here as no name; a blank
    /// address is accepted as `<>`, reported here as no address, which is what
    /// the commit box asks the user to fill in. A host-derived name or address
    /// (git's last resort, from the login and hostname) is deliberately not
    /// consulted: an identity the user never set is "not configured".
    pub fn identity(repo_path: &str) -> Result<GitIdentity, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::identity_in(&repo)
    }

    fn identity_in(repo: &Path) -> Result<GitIdentity, CommandError> {
        Self::identity_with(repo, &|name| std::env::var(name).ok())
    }

    /// [`Self::identity_in`] with the environment passed in: git's child
    /// inherits this process's `GIT_AUTHOR_*` / `EMAIL`. The `GIT_COMMITTER_*`
    /// pair plays no part: git resolves the committer ident separately.
    fn identity_with(
        repo: &Path,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<GitIdentity, CommandError> {
        // For display only (the commit box). The cache's stamp does not see a
        // file pulled in by `include.path`, so what it answers can be a
        // minute old: nothing that gates a write reads this, see
        // [`Self::identity_fresh`].
        Ok(Self::identity_from_config(&config_snapshot(repo)?, lookup))
    }

    /// The identity as git resolves it right now, from one `config --list`
    /// that bypasses the cache. A refusal to commit is decided on this: a
    /// cached "set" for a key the user just removed from an included file
    /// would let git record a host-derived address.
    fn identity_fresh(repo: &Path) -> Result<GitIdentity, CommandError> {
        Ok(Self::identity_from_config(
            &config_snapshot_fresh(repo)?,
            &|name| std::env::var(name).ok(),
        ))
    }

    /// [`Self::identity_with`] over a config listing already in hand.
    fn identity_from_config(
        config: &HashMap<String, String>,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> GitIdentity {
        // `Some(None)`: set but blank, which stops the search without an answer.
        let author_env = |name: &str| {
            lookup(name).map(|value| {
                let value = value.trim();
                (!value.is_empty()).then(|| value.to_string())
            })
        };
        // `--get` prints the trimmed last value; the listing keeps the last.
        let set = |key: &str| config.get(key).map(|value| value.trim().to_string());
        let non_blank = |key: &str| set(key).filter(|value| !value.is_empty());
        let name = match author_env("GIT_AUTHOR_NAME") {
            Some(blank_or_value) => blank_or_value,
            None => non_blank("author.name").or_else(|| non_blank("user.name")),
        };
        let email = match author_env("GIT_AUTHOR_EMAIL") {
            Some(blank_or_value) => blank_or_value,
            None => non_blank("author.email").or_else(|| match set("user.email") {
                // A set-but-blank `user.email` ends the search (`<>`); only an
                // absent one reaches `EMAIL`.
                Some(email) => (!email.is_empty()).then_some(email),
                None => lookup("EMAIL")
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty()),
            }),
        };
        GitIdentity { name, email }
    }

    /// Refuses before git runs when no identity is configured. Git would
    /// otherwise either fail with its own multi-line advice or, on a machine
    /// with a resolvable hostname, quietly record `user@host.local`.
    fn require_identity(repo: &Path) -> Result<(), CommandError> {
        let identity = Self::identity_fresh(repo)?;
        let missing: Vec<&str> = [
            ("user.name", identity.name.is_none()),
            ("user.email", identity.email.is_none()),
        ]
        .into_iter()
        .filter_map(|(key, absent)| absent.then_some(key))
        .collect();
        if missing.is_empty() {
            return Ok(());
        }
        // Typed where it is written: the commit box offers the identity prompt
        // on this kind, not on the wording (see `crate::ipc_error`).
        let kind = crate::ipc_error::IpcErrorKind::IdentityMissing;
        let message = format!(
            "{IDENTITY_MISSING}: {} {} not set. Set your name and email for this repository \
             or for every repository, then commit again.",
            missing.join(" and "),
            if missing.len() == 1 { "is" } else { "are" }
        );
        Err(CommandError::typed(kind, message))
    }

    /// Both identity guards every path that records a commit runs first: an
    /// identity must be configured, and it must not be the test fixture's.
    pub(crate) fn require_commit_identity(repo: &Path) -> Result<(), CommandError> {
        Self::require_identity(repo)?;
        Self::refuse_fixture_identity(repo, false)
    }

    /// Restores the checkout at `repo` after a merge this call started failed
    /// part-way (a conflict, a timeout), so the next merge does not find it
    /// parked. It undoes only state this call created: the caller has proved,
    /// under the lock and before merging, that the checkout had no operation
    /// and no unmerged entry, and `merged_tip` is the commit it merged, so a
    /// `MERGE_HEAD` that names anything else is somebody else's merge and is
    /// never aborted. `merge --abort` for a merge, falling back to
    /// `reset --merge`; `reset --merge` for a squash, which has no
    /// `MERGE_HEAD`. Unmerged entries with no marker are not this merge's (git
    /// writes a marker before it leaves any), so they are left alone and
    /// reported, never reset away. Other local changes survive either command.
    ///
    /// Each command is put to `gate` first, and a refusal is honoured: it is
    /// not run, and the refusal is the error, so what the audit trail records
    /// as blocked did not run. The checkout is then left parked for a person.
    /// Returns `Ok` only after re-reading the repository and finding no
    /// operation and no unmerged entry. Caller MUST hold the repository
    /// mutation lock.
    pub(crate) fn rollback_failed_merge_gated(
        repo: &Path,
        merged_tip: &str,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        Self::rollback_inner(repo, Some(merged_tip), gate)
    }

    /// [`Self::rollback_failed_merge_gated`] with every command allowed and
    /// whatever `MERGE_HEAD` is there taken as this merge's.
    #[cfg(test)]
    pub(crate) fn rollback_failed_merge_locked(repo: &Path) -> Result<(), CommandError> {
        Self::rollback_inner(repo, None, &mut |_| Ok(()))
    }

    fn rollback_inner(
        repo: &Path,
        merged_tip: Option<&str>,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        use crate::engine::repo_op::{detect_kind, OperationKind};
        let mut run = |args: &[&str]| -> Result<String, CommandError> {
            gate(&GateArgv::plain_args(args)).map_err(|reason| {
                reason.wrap(|reason| {
                    format!(
                        "the gate refused `git {}`, so it was not run: {reason}",
                        args.join(" ")
                    )
                })
            })?;
            git_text(repo, args)
        };
        // A refusal by the gate is final; any other failure may fall back.
        let refused = |e: &str| e.starts_with("the gate refused");
        match detect_kind(repo)? {
            Some(OperationKind::Merge) => {
                if let Some(tip) = merged_tip {
                    let head = std::fs::read_to_string(
                        crate::engine::git_cli::resolve_git_dir(repo)?.join("MERGE_HEAD"),
                    )
                    .map_err(|e| format!("could not read MERGE_HEAD: {e}"))?;
                    if !head.trim().eq_ignore_ascii_case(tip) {
                        return Err(format!(
                            "the merge parked in the checkout is of {}, not of the {tip} this call merged, so it is not this call's and was left alone",
                            head.trim()
                        ).into());
                    }
                }
                if let Err(abort) = run(&["merge", "--abort"]) {
                    if refused(abort.message()) {
                        return Err(abort);
                    }
                    run(&["reset", "--merge"]).map_err(|reset| {
                        if refused(reset.message()) {
                            reset
                        } else {
                            let abort = abort.message().to_string();
                            reset.wrap(|reset| {
                                format!(
                                    "`git merge --abort` failed ({abort}) and so did `git reset --merge` ({reset})"
                                )
                            })
                        }
                    })?;
                }
            }
            Some(OperationKind::SquashMerge) => {
                run(&["reset", "--merge"]).map_err(|e| {
                    if refused(e.message()) {
                        e
                    } else {
                        e.wrap(|e| format!("`git reset --merge` failed: {e}"))
                    }
                })?;
            }
            Some(other) => {
                return Err(format!(
                    "a {} is parked in the checkout, which this merge did not start; it was left alone",
                    other.label()
                ).into());
            }
            None => {
                if !git_text(repo, &["ls-files", "--unmerged"])?
                    .trim()
                    .is_empty()
                {
                    return Err("unmerged entries are in the index with no merge in progress, so they are not from this merge; they were left alone".into());
                }
            }
        }
        let mut left = Vec::new();
        if let Some(kind) = detect_kind(repo)? {
            left.push(format!("a {} is still in progress", kind.label()));
        }
        if !git_text(repo, &["ls-files", "--unmerged"])?
            .trim()
            .is_empty()
        {
            left.push("unmerged entries remain in the index".to_string());
        }
        if left.is_empty() {
            Ok(())
        } else {
            Err(format!("the checkout was not restored: {}", left.join("; ")).into())
        }
    }

    /// The argv pair [`Self::set_identity`] runs, program included. Shared
    /// with the command gate so the judged lines are the lines that run.
    pub fn identity_argv(scope: IdentityScope, name: &str, email: &str) -> [HostCommand; 2] {
        let line = |key: &'static str, value: &str| {
            HostCommand::git(["config"])
                .word(scope.flag())
                .word(key)
                .setting(value)
        };
        [line("user.name", name), line("user.email", email)]
    }

    /// Validates an identity before it is written to any config file.
    pub fn validate_identity(name: &str, email: &str) -> Result<(), CommandError> {
        let name = name.trim();
        let email = email.trim();
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err("Enter a name of 1 to 256 printable characters".into());
        }
        if name.contains(['<', '>']) {
            return Err("A name cannot contain < or >".into());
        }
        let valid_email = email.len() <= 320
            && !email
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '<' || c == '>')
            && email
                .rsplit_once('@')
                .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty());
        if !valid_email {
            return Err("Enter an email address such as you@example.org".into());
        }
        Ok(())
    }

    /// Writes `user.name` and `user.email` to the repository's or the user's
    /// global config. Values are trimmed; nothing is written unless both are
    /// valid.
    pub fn set_identity(
        repo_path: &str,
        name: &str,
        email: &str,
        scope: IdentityScope,
    ) -> Result<GitIdentity, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::validate_identity(name, email)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        for argv in Self::identity_argv(scope, name.trim(), email.trim()) {
            let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
            git_text(&repo, &args)?;
        }
        Self::identity_in(&repo)
    }

    pub fn commit(repo_path: &str, message: &str, amend: bool) -> Result<String, CommandError> {
        Self::commit_with_session(
            repo_path,
            message,
            amend,
            SecretPolicy::Enforce,
            false,
            None,
        )
    }

    /// [`Self::commit`] with the secret gate's policy and hook-bypass flag named.
    /// The staged changes are scanned under the mutation lock, so the index that
    /// was scanned is the index this process commits; a refusal leaves it as it
    /// was. `no_verify` only passes `--no-verify` to `git commit` and never
    /// bypasses [`SecretPolicy::Enforce`].
    pub fn commit_with_policy(
        repo_path: &str,
        message: &str,
        amend: bool,
        secrets: SecretPolicy,
        no_verify: bool,
    ) -> Result<String, CommandError> {
        Self::commit_with_session(repo_path, message, amend, secrets, no_verify, None)
    }

    /// [`Self::commit_with_policy`] with an optional verified session context.
    ///
    /// When `session` carries a non-blank `session_id`, attaches a deterministic
    /// `SessionEpisodeNote` to the newly created `HEAD` commit under
    /// `refs/notes/gitpulse/sessions`.
    pub fn commit_with_session(
        repo_path: &str,
        message: &str,
        amend: bool,
        secrets: SecretPolicy,
        no_verify: bool,
        session: Option<&CommitSessionContext>,
    ) -> Result<String, CommandError> {
        Self::commit_with_session_and_target(
            repo_path, message, amend, secrets, no_verify, session, None, None,
        )
    }

    /// [`Self::commit_with_session`] with optional `--fixup=<oid>` or
    /// `--squash=<oid>` targeting.
    ///
    /// Rejects combining `fixup_target` and `squash_target` with each other or
    /// with `amend`, validates any target with [`validate_oid_or_revision`],
    /// allows an empty message when a target is set, and passes `--no-edit`
    /// for `--squash=<oid>` with an empty message.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_with_session_and_target(
        repo_path: &str,
        message: &str,
        amend: bool,
        secrets: SecretPolicy,
        no_verify: bool,
        session: Option<&CommitSessionContext>,
        fixup_target: Option<&str>,
        squash_target: Option<&str>,
    ) -> Result<String, CommandError> {
        Self::commit_with_options(
            repo_path,
            message,
            amend,
            secrets,
            no_verify,
            session,
            fixup_target,
            FixupMode::Standard,
            squash_target,
            CommitOptions::default(),
        )
    }

    /// [`Self::commit_with_session_and_target`] with the fixup mode, sign-off,
    /// and signing chosen for this commit.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_with_options(
        repo_path: &str,
        message: &str,
        amend: bool,
        secrets: SecretPolicy,
        no_verify: bool,
        session: Option<&CommitSessionContext>,
        fixup_target: Option<&str>,
        fixup_mode: FixupMode,
        squash_target: Option<&str>,
        options: CommitOptions,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _skip = crate::hooks::git_hooks::skip_for_override(&secrets);
        if fixup_mode != FixupMode::Standard && fixup_target.is_none() {
            return Err("fixup_mode requires fixup_target".into());
        }
        if fixup_target.is_some() && squash_target.is_some() {
            return Err("Cannot combine --fixup and --squash".into());
        }
        if amend && (fixup_target.is_some() || squash_target.is_some()) {
            return Err("Cannot combine --amend with --fixup or --squash".into());
        }
        if let Some(target) = fixup_target {
            validate_oid_or_revision(target)?;
        }
        if let Some(target) = squash_target {
            validate_oid_or_revision(target)?;
        }
        let allow_empty = (amend && message.is_empty())
            || (fixup_target.is_some() && fixup_mode == FixupMode::Standard)
            || squash_target.is_some();
        if message.trim().is_empty() && !allow_empty {
            return Err(if fixup_mode != FixupMode::Standard {
                "Commit message must not be empty for fixup amend/reword".into()
            } else {
                "Commit message must not be empty".into()
            });
        }
        Self::require_identity(&repo)?;
        let effective_message = apply_provenance_trailers(&repo, message, session);
        let (output, commit_sha) = {
            let _wt_lock = worktree_mutation_lock(&repo);
            let _guard = _wt_lock.lock()?;
            // An empty message leaves git to reuse one that is already in
            // history; the push gate reads it there.
            let written = Some(effective_message.as_str()).filter(|m| !m.is_empty());
            guard_staged_secrets(&repo, &[], written, secrets)?;
            Self::refuse_fixture_identity(&repo, amend)?;
            let snapshot_cmd = if amend {
                "git commit --amend".to_string()
            } else if let Some(target) = fixup_target {
                format!("git commit --fixup={}{target}", fixup_mode.prefix())
            } else if let Some(target) = squash_target {
                format!("git commit --squash={target}")
            } else {
                "git commit".to_string()
            };
            let op_snapshot =
                Self::record_op_snapshot(repo_path, &snapshot_cmd, None, None, &OpAsk::default())?;
            let output = match Self::commit_inner(
                &repo,
                &effective_message,
                amend,
                no_verify,
                fixup_target,
                fixup_mode,
                squash_target,
                options,
            ) {
                Ok(out) => out,
                Err(err) => {
                    Self::cleanup_unused_op_snapshot(&repo, &op_snapshot);
                    return Err(err);
                }
            };
            Self::finish_op_snapshot(&repo, &op_snapshot);
            let sha = if session.and_then(CommitSessionContext::to_note).is_some() {
                Some(git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string())
            } else {
                None
            };
            (output, sha)
        };
        if let Some(sha) = commit_sha.as_deref() {
            record_commit_session_note(&repo, sha, session)?;
        }
        Ok(output)
    }

    /// The one line a commit runs, with the program name first. Shared by the
    /// command gate and [`Self::commit_inner`], so the judged flags are the
    /// flags that run.
    ///
    /// An amend with an empty message is `--amend --no-edit`, never a
    /// fictional `-m ''`.
    pub fn commit_argv(
        message: &str,
        amend: bool,
        no_verify: bool,
        fixup_target: Option<&str>,
        fixup_mode: FixupMode,
        squash_target: Option<&str>,
        options: CommitOptions,
    ) -> Result<Vec<String>, CommandError> {
        if fixup_mode != FixupMode::Standard && fixup_target.is_none() {
            return Err("fixup_mode requires fixup_target".into());
        }
        if fixup_target.is_some() && squash_target.is_some() {
            return Err("Cannot combine --fixup and --squash".into());
        }
        if amend && (fixup_target.is_some() || squash_target.is_some()) {
            return Err("Cannot combine --amend with --fixup or --squash".into());
        }
        if let Some(target) = fixup_target {
            validate_oid_or_revision(target)?;
        }
        if let Some(target) = squash_target {
            validate_oid_or_revision(target)?;
        }
        if fixup_mode != FixupMode::Standard && message.trim().is_empty() {
            return Err("Commit message must not be empty for fixup amend/reword".into());
        }
        let mut args = vec!["git".to_string(), "commit".to_string()];
        if let Some(target) = fixup_target {
            match fixup_mode {
                FixupMode::Standard => {
                    args.push(format!("--fixup={target}"));
                    if !message.is_empty() {
                        args.push("-m".into());
                        args.push(message.to_string());
                    }
                }
                FixupMode::Amend | FixupMode::Reword => {
                    args.push(format!("--fixup={}{target}", fixup_mode.prefix()));
                    if fixup_mode == FixupMode::Reword {
                        args.push("--allow-empty".into());
                    }
                    // The message reaches git through an editor, and git then
                    // drops every line starting with `#` unless told not to.
                    args.push("--cleanup=whitespace".into());
                }
            }
        } else if let Some(target) = squash_target {
            args.push(format!("--squash={target}"));
            if message.is_empty() {
                args.push("--no-edit".into());
            } else {
                args.push("-m".into());
                args.push(message.to_string());
            }
        } else if amend && message.is_empty() {
            args.push("--amend".into());
            args.push("--no-edit".into());
        } else {
            args.push("-m".into());
            args.push(message.to_string());
            if amend {
                args.push("--amend".into());
            }
        }
        if options.signoff {
            args.push("--signoff".into());
        }
        match options.sign {
            Some(true) => args.push("--gpg-sign".into()),
            Some(false) => args.push("--no-gpg-sign".into()),
            None => {}
        }
        if no_verify {
            args.push("--no-verify".into());
        }
        Ok(args)
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_inner(
        repo: &Path,
        message: &str,
        amend: bool,
        no_verify: bool,
        fixup_target: Option<&str>,
        fixup_mode: FixupMode,
        squash_target: Option<&str>,
        options: CommitOptions,
    ) -> Result<String, CommandError> {
        let argv = Self::commit_argv(
            message,
            amend,
            no_verify,
            fixup_target,
            fixup_mode,
            squash_target,
            options,
        )?;
        Self::refuse_fixture_identity(repo, amend)?;
        if let Some(target) = fixup_target.filter(|_| fixup_mode != FixupMode::Standard) {
            let target_subject = git_text(
                repo,
                &[
                    "log",
                    "-1",
                    "--no-show-signature",
                    "--encoding=UTF-8",
                    "--format=%s",
                    target,
                ],
            )?;
            let target_subject = target_subject.trim_end_matches(['\r', '\n']);
            let mut full_msg = format!("amend! {target_subject}\n\n{}", message.trim_end());
            if options.signoff {
                if let Ok(ident) = git_text(repo, &["var", "GIT_COMMITTER_IDENT"]) {
                    if let Some(end) = ident.rfind('>') {
                        let name_email = ident[..=end].trim();
                        let signoff_line = format!("Signed-off-by: {name_email}");
                        if !full_msg.lines().any(|line| line.trim() == signoff_line) {
                            full_msg.push_str("\n\n");
                            full_msg.push_str(&signoff_line);
                        }
                    }
                }
            }
            full_msg.push('\n');
            let msg_file = FixupMessageFile::write(repo, &full_msg)?;
            return git_text_with_editor_file(repo, &Self::argv_refs(&argv)[1..], &msg_file.path)
                .map_err(|e| crate::engine::stash::keep_autostash(repo, e));
        }
        // A commit that concludes an autostashed merge puts the changes back
        // only after its hooks.
        git_text(repo, &Self::argv_refs(&argv)[1..])
            .map_err(|e| crate::engine::stash::keep_autostash(repo, e))
    }

    /// The add argv [`GitWriter::quick_commit`] runs. The command layer must
    /// judge `git` plus these args, never a paraphrased `-A` / pathspec form.
    pub(crate) const QUICK_COMMIT_ADD_ARGV: &'static [&'static str] = &["add", "--all"];

    /// Stage every tracked change and untracked non-ignored file, then commit,
    /// under one mutation-lock acquisition.
    ///
    /// Interactive "quick commit" uses this rather than `stageAll` + `commit()`,
    /// which spans two lock acquisitions and can absorb a concurrent writer's
    /// index. Unmerged paths refuse before `add` so a conflicted tree is never
    /// silently marked resolved. Ignored untracked files stay untracked —
    /// `git add --all` does not force them.
    pub fn quick_commit(repo_path: &str, message: &str) -> Result<String, CommandError> {
        Self::quick_commit_with_session(repo_path, message, SecretPolicy::Enforce, false, None)
    }

    /// [`Self::quick_commit`] with the secret gate's policy and hook-bypass flag
    /// named. The scan runs after `add --all`, so it reads what the commit will
    /// record. A refusal leaves those files staged and nothing committed, even
    /// when `no_verify` is true.
    pub fn quick_commit_with_policy(
        repo_path: &str,
        message: &str,
        secrets: SecretPolicy,
        no_verify: bool,
    ) -> Result<String, CommandError> {
        Self::quick_commit_with_session(repo_path, message, secrets, no_verify, None)
    }

    /// [`Self::quick_commit_with_policy`] with an optional verified session context.
    ///
    /// When `session` carries a non-blank `session_id`, attaches a deterministic
    /// `SessionEpisodeNote` to the newly created `HEAD` commit under
    /// `refs/notes/gitpulse/sessions`.
    pub fn quick_commit_with_session(
        repo_path: &str,
        message: &str,
        secrets: SecretPolicy,
        no_verify: bool,
        session: Option<&CommitSessionContext>,
    ) -> Result<String, CommandError> {
        Self::quick_commit_with_options(
            repo_path,
            message,
            secrets,
            no_verify,
            session,
            CommitOptions::default(),
        )
    }

    /// [`Self::quick_commit_with_session`] with the sign-off and signing chosen
    /// for this commit.
    pub fn quick_commit_with_options(
        repo_path: &str,
        message: &str,
        secrets: SecretPolicy,
        no_verify: bool,
        session: Option<&CommitSessionContext>,
        options: CommitOptions,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _skip = crate::hooks::git_hooks::skip_for_override(&secrets);
        if message.trim().is_empty() {
            return Err("Commit message must not be empty".into());
        }
        let effective_message = apply_provenance_trailers(&repo, message, session);
        let (output, commit_sha) = {
            let _wt_lock = worktree_mutation_lock(&repo);
            let _guard = _wt_lock.lock()?;
            let output = Self::quick_commit_inner(
                &repo,
                repo_path,
                &effective_message,
                secrets,
                no_verify,
                options,
            )?;
            let sha = if session.and_then(CommitSessionContext::to_note).is_some() {
                Some(git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string())
            } else {
                None
            };
            (output, sha)
        };
        if let Some(sha) = commit_sha.as_deref() {
            record_commit_session_note(&repo, sha, session)?;
        }
        Ok(output)
    }

    fn quick_commit_inner(
        repo: &Path,
        repo_path: &str,
        message: &str,
        secrets: SecretPolicy,
        no_verify: bool,
        options: CommitOptions,
    ) -> Result<String, CommandError> {
        Self::require_commit_identity(repo)?;
        let unmerged = git_text(repo, &["ls-files", "--unmerged"])?;
        if !unmerged.trim().is_empty() {
            return Err("Resolve merge conflicts before committing.".into());
        }
        git_text(repo, Self::QUICK_COMMIT_ADD_ARGV)?;
        guard_staged_secrets(repo, &[], Some(message), secrets)?;
        // After the add: a stash keeps a new file only once it is staged, and an
        // undo takes each file the commit added off the disk.
        let op_snapshot = Self::record_op_snapshot(
            repo_path,
            "git commit (quick)",
            None,
            None,
            &OpAsk::default(),
        )?;
        let run = Self::commit_inner(
            repo,
            message,
            false,
            no_verify,
            None,
            FixupMode::Standard,
            None,
            options,
        );
        match run {
            Ok(_) => Self::finish_op_snapshot(repo, &op_snapshot),
            Err(_) => Self::cleanup_unused_op_snapshot(repo, &op_snapshot),
        }
        run
    }

    /// Commit exactly `files`, preserving unrelated staged and unstaged work,
    /// under a single mutation-lock acquisition.
    ///
    /// `stage_file()` followed by `commit()` spans two lock acquisitions, so a
    /// concurrent writer can commit the shared index in between and absorb the
    /// staged bytes into its own commit. Programmatic callers (automation,
    /// agents, batch tooling) need stage+commit to be one indivisible
    /// mutation; this is that primitive. Interactive flows that intentionally
    /// commit whatever the user staged keep using `stage_file()` + `commit()`.
    pub fn commit_files(
        repo_path: &str,
        message: &str,
        files: &[String],
    ) -> Result<String, CommandError> {
        Self::commit_files_with_session(repo_path, message, files, None)
    }

    /// [`Self::commit_files`] with an optional verified session context.
    ///
    /// When `session` carries a non-blank `session_id`, attaches a deterministic
    /// `SessionEpisodeNote` to the newly created `HEAD` commit under
    /// `refs/notes/gitpulse/sessions`.
    pub fn commit_files_with_session(
        repo_path: &str,
        message: &str,
        files: &[String],
        session: Option<&CommitSessionContext>,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        if message.trim().is_empty() {
            return Err("Commit message must not be empty".into());
        }
        let paths = literal_paths(&repo, files)?;
        Self::require_commit_identity(&repo)?;
        let (output, commit_sha) = {
            let _wt_lock = worktree_mutation_lock(&repo);
            let _guard = _wt_lock.lock()?;
            Self::refuse_if_parked(&repo, "commit selected files")?;
            let mut input = Vec::new();
            for path in &paths {
                input.extend_from_slice(path.as_bytes());
                input.push(0);
            }
            git_with_stdin(
                &repo,
                &["add", "--pathspec-from-file=-", "--pathspec-file-nul"],
                &input,
            )?;
            // `--only` commits these paths and nothing else staged, so the scan
            // reads exactly these paths: the same `:(literal)` strings the commit
            // is handed, so the two cannot match different files. Programmatic
            // callers have no person to override a refusal.
            let effective_message = apply_provenance_trailers(&repo, message, session);
            guard_staged_secrets(
                &repo,
                &paths,
                Some(&effective_message),
                SecretPolicy::Enforce,
            )?;
            let output = git_with_stdin(
                &repo,
                &[
                    "commit",
                    "--only",
                    "-m",
                    &effective_message,
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                &input,
            )
            .map(crate::engine::process::text_from_bytes)?;
            let sha = if session.and_then(CommitSessionContext::to_note).is_some() {
                Some(git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string())
            } else {
                None
            };
            (output, sha)
        };
        if let Some(sha) = commit_sha.as_deref() {
            record_commit_session_note(&repo, sha, session)?;
        }
        Ok(output)
    }

    /// The one argv [`Self::checkout_branch`] runs for `branch_name`, with the
    /// program name first, so the write gate judges exactly the line that runs.
    ///
    /// `switch` only ever lands on a branch, so no spelling here can detach
    /// HEAD. A local branch is switched to by name. A remote-tracking name such
    /// as `origin/feature` (what a remote row in the UI carries) is mapped to
    /// its local tracking branch: switched to when it exists, created with
    /// `--track` when it does not. Anything else goes through `--guess`, which
    /// creates a local branch from a single remote twin. A tag or an object id
    /// is not a branch and is refused; [`Self::checkout_detached`] is the
    /// explicit way to land on one.
    ///
    /// The answer is a snapshot of the refs and config. A caller that gets it
    /// approved must run it through [`Self::checkout_branch_judged`], which
    /// re-derives it under the repository lock and refuses if it changed.
    pub fn checkout_branch_argv(
        repo_path: &str,
        branch_name: &str,
    ) -> Result<Vec<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::checkout_branch_argv_in(&repo, branch_name)
    }

    fn checkout_branch_argv_in(
        repo: &Path,
        branch_name: &str,
    ) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(branch_name)?;
        let ref_exists = |full: &str| -> Result<bool, CommandError> {
            Ok(git_captured(repo, &["show-ref", "--verify", "--quiet", full])?.success)
        };
        let argv = |rest: &[&str]| -> Vec<String> {
            std::iter::once("git")
                .chain(rest.iter().copied())
                .map(String::from)
                .collect()
        };
        if ref_exists(&format!("refs/heads/{branch_name}"))? {
            return Ok(argv(&["switch", branch_name]));
        }
        if ref_exists(&format!("refs/remotes/{branch_name}"))? {
            // Read fresh: a branch is created or chosen on this answer.
            let remotes = crate::engine::git_reader::configured_remote_names_fresh(repo)?;
            let mut owners = remotes.iter().filter(|remote| {
                branch_name.len() > remote.len()
                    && branch_name.starts_with(remote.as_str())
                    && branch_name.as_bytes()[remote.len()] == b'/'
            });
            let (Some(remote), None) = (owners.next(), owners.next()) else {
                return Err(format!(
                    "'{branch_name}' does not name exactly one configured remote's branch; \
                     check it out by its local name"
                )
                .into());
            };
            let local = &branch_name[remote.len() + 1..];
            validate_ref_name(local)?;
            if local == "HEAD" {
                return Err(
                    format!("'{branch_name}' is the remote's HEAD pointer, not a branch").into(),
                );
            }
            if ref_exists(&format!("refs/heads/{local}"))? {
                let upstream = git_text(
                    repo,
                    &[
                        "for-each-ref",
                        "--format=%(upstream)",
                        &format!("refs/heads/{local}"),
                    ],
                )?;
                let upstream = upstream.trim();
                if !upstream.is_empty() && upstream != format!("refs/remotes/{branch_name}") {
                    return Err(format!(
                        "local branch '{local}' tracks {upstream}, not '{branch_name}'; \
                         switch to '{local}' by name, or rename it first"
                    )
                    .into());
                }
                return Ok(argv(&["switch", local]));
            }
            // `--track` alone names the new branch by dropping everything up to
            // the first slash, which is wrong for a remote called `a/b`; name it.
            return Ok(argv(&["switch", "--track", "-c", local, branch_name]));
        }
        Ok(argv(&["switch", "--guess", branch_name]))
    }

    /// Switches to a branch, creating the local tracking branch for a remote
    /// one, and reports whether HEAD ended up detached. There is no fallback
    /// to `checkout <name>`: it detaches HEAD for a remote-tracking ref, a tag
    /// or an object id and reported that as a branch checkout. A refused
    /// `switch` (dirty tree, ambiguous or missing name) is the error.
    pub fn checkout_branch(
        repo_path: &str,
        branch_name: &str,
    ) -> Result<CheckoutOutcome, CommandError> {
        Self::checkout_branch_locked(repo_path, branch_name, None)
    }

    /// [`Self::checkout_branch`] for a caller whose policy gate approved
    /// `judged` (from [`Self::checkout_branch_argv`]). The argv is derived again
    /// under the repository lock; if refs or config moved in between and it is
    /// no longer the approved line, nothing runs.
    pub fn checkout_branch_judged(
        repo_path: &str,
        branch_name: &str,
        judged: &[String],
    ) -> Result<CheckoutOutcome, CommandError> {
        Self::checkout_branch_locked(repo_path, branch_name, Some(judged))
    }

    fn checkout_branch_locked(
        repo_path: &str,
        branch_name: &str,
        judged: Option<&[String]>,
    ) -> Result<CheckoutOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let argv = Self::checkout_branch_argv_in(&repo, branch_name)?;
        if let Some(judged) = judged {
            if judged != argv.as_slice() {
                return Err(format!(
                    "'{branch_name}' now resolves to `{}`, not the approved `{}`; \
                     the repository changed, try again",
                    argv.join(" "),
                    judged.join(" ")
                )
                .into());
            }
        }
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        git_text(&repo, &args)?;
        Self::checkout_outcome(&repo)
    }

    /// Checks out a commit, tag or other revision with HEAD detached. This is
    /// the named way to detach: [`Self::checkout_branch`] never does.
    pub fn checkout_detached_argv(revision: &str) -> Result<Vec<String>, CommandError> {
        validate_oid_or_revision(revision)?;
        Ok(["git", "switch", "--detach", revision]
            .into_iter()
            .map(String::from)
            .collect())
    }

    pub fn checkout_detached(
        repo_path: &str,
        revision: &str,
    ) -> Result<CheckoutOutcome, CommandError> {
        let argv = Self::checkout_detached_argv(revision)?;
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        git_text(&repo, &args)?;
        Self::checkout_outcome(&repo)
    }

    fn checkout_outcome(repo: &Path) -> Result<CheckoutOutcome, CommandError> {
        Ok(CheckoutOutcome {
            detached: crate::engine::git_reader::head_branch(repo)?.is_none(),
        })
    }

    /// The borrowed form of an owned argv, for the callers (the command gate,
    /// `git_text`) that take `&[&str]`.
    pub fn argv_refs(argv: &[String]) -> Vec<&str> {
        argv.iter().map(String::as_str).collect()
    }

    /// Git's argv for `branch <name> [<start>]`, validated.
    ///
    /// Shared by the command gate and [`Self::create_branch`], so the judged
    /// line is the line that runs, and a name the writer refuses is refused
    /// here, before the gate is asked about it.
    pub fn create_branch_argv(
        branch_name: &str,
        start_point: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(branch_name)?;
        let mut argv = vec!["git".into(), "branch".into(), branch_name.into()];
        if let Some(sp) = start_point {
            // Start points are revisions, not refs-to-create: HEAD~1 and raw
            // oids are legal here. Reflog/peel grammar stays excluded by
            // validate_oid_or_revision on purpose.
            validate_oid_or_revision(sp)?;
            argv.push(sp.into());
        }
        Ok(argv)
    }

    /// Git's argv for `branch -d|-D <name>`, validated like [`Self::create_branch_argv`].
    pub fn delete_branch_argv(branch_name: &str, force: bool) -> Result<Vec<String>, CommandError> {
        validate_agent_ref_name(branch_name)?;
        Ok(vec![
            "git".into(),
            "branch".into(),
            if force { "-D" } else { "-d" }.into(),
            branch_name.into(),
        ])
    }

    /// Git's argv for `branch -m <old> <new>`, validated like [`Self::create_branch_argv`].
    pub fn rename_branch_argv(old_name: &str, new_name: &str) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(old_name)?;
        validate_short_ref_name(new_name)?;
        Ok(vec![
            "git".into(),
            "branch".into(),
            "-m".into(),
            old_name.into(),
            new_name.into(),
        ])
    }

    /// Git's argv for `branch -f <name> <target>`, validated like [`Self::create_branch_argv`].
    ///
    /// Shared by the command gate and [`Self::force_move_branch`] so the judged
    /// line is always the line that executes.
    pub fn force_move_branch_argv(
        branch_name: &str,
        target: &str,
    ) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(branch_name)?;
        validate_oid_or_revision(target)?;
        Ok(vec![
            "git".into(),
            "branch".into(),
            "-f".into(),
            branch_name.into(),
            target.into(),
        ])
    }

    /// Git's argv that makes local `branch_name` track `upstream`, a full
    /// `refs/remotes/…` ref, or stop tracking anything when it is `None`.
    ///
    /// The full ref is required because a short `origin/x` would name a local
    /// branch literally called `origin/x` before the remote-tracking one.
    pub fn set_upstream_argv(
        branch_name: &str,
        upstream: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(branch_name)?;
        let option = match upstream {
            Some(full_ref) => {
                let Some(short) = full_ref.strip_prefix("refs/remotes/") else {
                    return Err(format!("'{full_ref}' is not a remote branch").into());
                };
                validate_short_ref_name(short)?;
                format!("--set-upstream-to={full_ref}")
            }
            None => "--unset-upstream".into(),
        };
        Ok(vec![
            "git".into(),
            "branch".into(),
            option,
            branch_name.into(),
        ])
    }

    /// Git's argv for `switch --orphan <name>`, validated like [`Self::create_branch_argv`].
    ///
    /// Shared by the command gate and [`Self::create_orphan_branch`] so the
    /// judged line is always the line that executes.
    pub fn create_orphan_branch_argv(branch_name: &str) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(branch_name)?;
        Ok(vec![
            "git".into(),
            "switch".into(),
            "--orphan".into(),
            branch_name.into(),
        ])
    }

    /// Git's argv for `apply --cached --unidiff-zero --recount -`: the line
    /// both selective stage and selective unstage judge and
    /// [`Self::apply_patch_to_index`] runs. It takes no input, so there is
    /// nothing to validate.
    pub fn apply_patch_to_index_argv() -> Vec<&'static str> {
        vec![
            "git",
            "apply",
            "--cached",
            "--unidiff-zero",
            "--recount",
            "-",
        ]
    }

    /// The line that discarding selected lines, and undoing it, judge and
    /// [`Self::apply_patch_to_worktree`] runs. `apply.whitespace=fix` would
    /// rewrite the lines that come back, hence `--whitespace=nowarn`.
    pub fn apply_patch_to_worktree_argv(direction: PatchDirection) -> Vec<&'static str> {
        let mut argv = vec![
            "git",
            "apply",
            "--unidiff-zero",
            "--recount",
            "--whitespace=nowarn",
        ];
        if direction == PatchDirection::Reverse {
            argv.push("-R");
        }
        argv.push("-");
        argv
    }

    /// Validates a GPG/SSH signing key identifier passed to `git tag -u <keyid>`.
    /// Rejects empty strings, leading `-` (flag injection), NUL bytes, and ASCII
    /// control characters before building argv.
    pub(crate) fn validate_signing_key(key: &str) -> Result<(), CommandError> {
        if key.is_empty() || key.trim().is_empty() {
            return Err("Signing key cannot be empty".into());
        }
        if key.starts_with('-') {
            return Err("Signing key cannot start with '-'".into());
        }
        if key.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
            return Err("Signing key contains invalid control characters".into());
        }
        Ok(())
    }

    /// Git's argv for creating a tag (lightweight, annotated, or signed),
    /// validated like [`Self::create_branch_argv`].
    pub fn create_tag_argv(
        tag_name: &str,
        commit_id: Option<&str>,
        message: Option<&str>,
        sign: bool,
        signing_key: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        validate_short_ref_name(tag_name)?;
        if let Some(cid) = commit_id {
            validate_oid(cid)?;
        }
        if let Some(key) = signing_key {
            Self::validate_signing_key(key)?;
        }
        let mut argv: Vec<String> = vec!["git".into(), "tag".into()];
        if sign || signing_key.is_some() {
            let msg = message
                .filter(|m| !m.trim().is_empty())
                .ok_or_else(|| CommandError::from("Signed tags require a non-empty tag message"))?;
            if let Some(key) = signing_key {
                argv.extend([
                    "-u".into(),
                    key.into(),
                    tag_name.into(),
                    "-m".into(),
                    msg.into(),
                ]);
            } else {
                argv.extend(["-s".into(), tag_name.into(), "-m".into(), msg.into()]);
            }
        } else if let Some(msg) = message {
            argv.extend(["-a".into(), tag_name.into(), "-m".into(), msg.into()]);
        } else {
            argv.push(tag_name.into());
        }
        if let Some(cid) = commit_id {
            argv.push(cid.into());
        }
        Ok(argv)
    }

    /// Git's argv for `tag -d <name>`, validated like [`Self::create_branch_argv`].
    pub fn delete_tag_argv(tag_name: &str) -> Result<Vec<String>, CommandError> {
        validate_agent_ref_name(tag_name)?;
        Ok(vec![
            "git".into(),
            "tag".into(),
            "-d".into(),
            tag_name.into(),
        ])
    }

    /// Git's argv for pushing exactly one tag, by its fully-qualified ref so
    /// an ambiguous branch/tag name cannot publish the wrong object. It names
    /// the remote, never its URL, so nothing credential-bearing is judged.
    /// Validated like [`Self::create_branch_argv`].
    pub fn push_tag_argv(remote: &str, tag: &str) -> Result<Vec<String>, CommandError> {
        validate_agent_ref_name(remote)?;
        validate_short_ref_name(tag)?;
        Ok(vec![
            "git".into(),
            "push".into(),
            remote.into(),
            format!("refs/tags/{tag}"),
        ])
    }

    /// Git's argv for deleting exactly one tag on a remote, by its
    /// fully-qualified ref so a branch of the same name is never the one that
    /// goes. Validated like [`Self::push_tag_argv`].
    pub fn delete_remote_tag_argv(remote: &str, tag: &str) -> Result<Vec<String>, CommandError> {
        validate_agent_ref_name(remote)?;
        validate_short_ref_name(tag)?;
        Ok(vec![
            "git".into(),
            "push".into(),
            remote.into(),
            "--delete".into(),
            format!("refs/tags/{tag}"),
        ])
    }

    const STACKS_FILE_NAME: &'static str = "stacks.json";
    const STACKS_LOCK_NAME: &'static str = "stacks.lock";
    const STACKS_FILE_CAP: usize = 4 * 1024 * 1024;

    fn rev_parse_commit_oid(repo: &Path, rev: &str) -> Result<String, CommandError> {
        let spec = format!("{rev}^{{commit}}");
        let run = git_captured(repo, &["rev-parse", "--verify", "--quiet", &spec])?
            .require_complete("git rev-parse")?;
        if !run.success {
            return Err(format!("Could not resolve commit '{rev}'").into());
        }
        let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if !is_full_oid(&oid) {
            return Err(format!("Resolved '{rev}' to invalid commit id '{oid}'").into());
        }
        Ok(oid)
    }

    fn stacks_paths(repo: &Path) -> Result<(PathBuf, PathBuf), CommandError> {
        let common = resolve_git_common_dir(repo)?;
        let dir = common.join("gitpulse");
        Ok((
            dir.join(Self::STACKS_FILE_NAME),
            dir.join(Self::STACKS_LOCK_NAME),
        ))
    }

    /// Read `<common>/gitpulse/stacks.json`. `waylode_stack_info` reaches this
    /// for an inert repository, one nobody approved, so the repository's own
    /// files decide nothing about where the read lands: the `gitpulse`
    /// directory must be a real directory, not a symlink to somewhere else,
    /// and the file is opened once, without following a symlink, and
    /// classified from its own descriptor (no stat-then-open gap).
    fn read_stacks_file(path: &Path) -> Result<StacksFile, CommandError> {
        use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
        if let Some(dir) = path.parent() {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(format!(
                        "Refusing stack metadata directory {} that is not a real directory",
                        dir.display()
                    )
                    .into());
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(StacksFile::default());
                }
                Err(err) => {
                    return Err(format!(
                        "Failed to stat stack metadata directory {}: {err}",
                        dir.display()
                    )
                    .into());
                }
            }
        }
        let buf = match read_bounded_nofollow(path, Self::STACKS_FILE_CAP) {
            Ok(buf) => buf,
            Err(BoundedRead::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StacksFile::default());
            }
            Err(BoundedRead::NotRegular) => {
                return Err(format!(
                    "Refusing non-regular stack metadata file {}",
                    path.display()
                )
                .into());
            }
            Err(BoundedRead::TooLarge | BoundedRead::Grew) => {
                return Err(format!(
                    "Stack metadata {} exceeds {} byte cap",
                    path.display(),
                    Self::STACKS_FILE_CAP
                )
                .into());
            }
            Err(BoundedRead::Io(err)) => {
                // On Unix a symlink in the final component fails the
                // no-follow open (ELOOP); say so rather than "failed to open".
                #[cfg(unix)]
                if err.raw_os_error() == Some(libc::ELOOP) {
                    return Err(format!(
                        "Refusing non-regular stack metadata file {}",
                        path.display()
                    )
                    .into());
                }
                return Err(
                    format!("Failed to read stack metadata {}: {err}", path.display()).into(),
                );
            }
        };
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(StacksFile::default());
        }
        let value: serde_json::Value = serde_json::from_slice(&buf).map_err(|e| {
            CommandError::from(format!(
                "Failed to parse stack metadata {}: {e}",
                path.display()
            ))
        })?;
        if let Some(raw_version) = value.get("version") {
            let Some(version) = raw_version.as_u64() else {
                return Err(CommandError::from(format!(
                    "Stack metadata {} has invalid schema version field",
                    path.display()
                )));
            };
            if version > u64::from(STACKS_SCHEMA_VERSION) {
                return Err(CommandError::from(format!(
                    "Stack metadata {} uses schema version {version}, which is newer than this build supports ({STACKS_SCHEMA_VERSION}). Update Waylode before modifying stacks.",
                    path.display()
                )));
            }
            if version == 0 {
                return Err(CommandError::from(format!(
                    "Stack metadata {} has unsupported schema version 0",
                    path.display()
                )));
            }
        }
        let mut parsed: StacksFile = serde_json::from_value(value).map_err(|e| {
            CommandError::from(format!(
                "Failed to parse stack metadata {}: {e}",
                path.display()
            ))
        })?;
        parsed.version = STACKS_SCHEMA_VERSION;
        Ok(parsed)
    }

    fn write_stacks_file_atomic(path: &Path, data: &StacksFile) -> Result<(), CommandError> {
        use std::io::Write;
        static NEXT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut stamped = data.clone();
        stamped.version = STACKS_SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&stamped)
            .map_err(|e| CommandError::from(format!("Failed to serialize stack metadata: {e}")))?;
        if bytes.len() > Self::STACKS_FILE_CAP {
            return Err(
                format!("Stack metadata exceeds {} byte cap", Self::STACKS_FILE_CAP).into(),
            );
        }
        let Some(parent) = path.parent() else {
            return Err("Stack metadata path has no parent".into());
        };
        std::fs::create_dir_all(parent).map_err(|e| {
            CommandError::from(format!(
                "Failed to create stack metadata dir {}: {e}",
                parent.display()
            ))
        })?;
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(
                    format!("Refusing symlinked stack metadata dir {}", parent.display()).into(),
                );
            }
        }
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                return Err(
                    format!("Refusing symlinked stack metadata file {}", path.display()).into(),
                );
            }
        }
        let seq = NEXT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = parent.join(format!("stacks.{}.{seq}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let write_result = (|| -> std::io::Result<()> {
            let mut file = options.open(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to write stack metadata {}: {err}", path.display()).into());
        }
        Ok(())
    }

    fn mutate_stacks_file(
        repo: &Path,
        mutate: impl FnOnce(&mut StacksFile) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        let (stacks_path, lock_path) = Self::stacks_paths(repo)?;
        let _lock =
            acquire_mutation_file_lock(&lock_path, std::time::Duration::from_secs(10), None)?;
        let mut data = Self::read_stacks_file(&stacks_path)?;
        mutate(&mut data)?;
        if data.branches.is_empty() {
            match std::fs::remove_file(&stacks_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!(
                    "Failed to remove empty stack metadata {}: {err}",
                    stacks_path.display()
                )
                .into()),
            }
        } else {
            Self::write_stacks_file_atomic(&stacks_path, &data)
        }
    }

    fn read_stack_metadata_with_bases_local(
        repo: &Path,
    ) -> Result<ParsedStackConfig, CommandError> {
        let (stacks_path, _) = Self::stacks_paths(repo)?;
        let data = Self::read_stacks_file(&stacks_path)?;
        let mut parents = HashMap::new();
        let mut base_oids = HashMap::new();
        for (branch, entry) in data.branches {
            if validate_short_ref_name(&branch).is_err()
                || validate_short_ref_name(&entry.parent).is_err()
                || branch == entry.parent
            {
                continue;
            }
            let base_oid = entry.base_oid.filter(|oid| validate_oid(oid).is_ok());
            if let Some(ref oid) = base_oid {
                base_oids.insert(branch.clone(), oid.clone());
            }
            parents.insert(
                branch,
                StackBranchMeta {
                    parent_branch: entry.parent,
                    base_oid,
                    one_of_several: entry.one_of_several,
                },
            );
        }
        Ok(ParsedStackConfig { parents, base_oids })
    }

    /// Persists `(parent_branch, base_oid)` for `branch` in
    /// `<common_git_dir>/gitpulse/stacks.json`.
    pub fn set_stack_parent(
        repo: &Path,
        branch: &str,
        parent: &str,
        base_oid: Option<&str>,
    ) -> Result<(), CommandError> {
        Self::set_stack_entry(repo, branch, parent, base_oid, false)
    }

    /// [`Self::set_stack_parent`], for one that may only mark the commit of another:
    /// see [`StackBranchMeta::one_of_several`].
    pub(crate) fn set_stack_entry(
        repo: &Path,
        branch: &str,
        parent: &str,
        base_oid: Option<&str>,
        one_of_several: bool,
    ) -> Result<(), CommandError> {
        validate_short_ref_name(branch)?;
        validate_short_ref_name(parent)?;
        if branch == parent {
            return Err("A branch cannot be stacked onto itself".into());
        }
        if let Some(oid) = base_oid {
            validate_oid(oid)?;
        }
        let branch_key = branch.to_string();
        let entry = StackFileEntry {
            parent: parent.to_string(),
            base_oid: base_oid.map(str::to_string),
            one_of_several,
        };
        Self::mutate_stacks_file(repo, |data| {
            data.branches.insert(branch_key, entry);
            Ok(())
        })
    }

    /// Removes persisted stack metadata for `branch` from
    /// `<common_git_dir>/gitpulse/stacks.json`.
    pub fn clear_stack_metadata(repo: &Path, branch: &str) -> Result<(), CommandError> {
        validate_short_ref_name(branch)?;
        Self::mutate_stacks_file(repo, |data| {
            data.branches.remove(branch);
            Ok(())
        })
    }

    /// Reads all persisted `(parent_branch, base_oid)` edges from
    /// `<common_git_dir>/gitpulse/stacks.json`.
    pub fn read_stack_metadata(
        repo: &Path,
    ) -> Result<HashMap<String, StackBranchMeta>, CommandError> {
        Self::read_stack_metadata_with_bases_local(repo).map(|parsed| parsed.parents)
    }

    /// Reads the persisted `base_oid` for `branch` from
    /// `<common_git_dir>/gitpulse/stacks.json`, if set.
    pub fn read_branch_base_oid(repo: &Path, branch: &str) -> Result<Option<String>, CommandError> {
        validate_short_ref_name(branch)?;
        Self::read_stack_metadata_with_bases_local(repo)
            .map(|mut parsed| parsed.base_oids.remove(branch))
    }

    pub fn create_branch(
        repo_path: &str,
        branch_name: &str,
        start_point: Option<&str>,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::create_branch_argv(branch_name, start_point)?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        let resolved_parent = match start_point {
            None | Some("HEAD") => match crate::engine::git_reader::head_branch(&repo)? {
                Some(cur) if cur != branch_name => {
                    Self::rev_parse_commit_oid(&repo, &format!("refs/heads/{cur}"))
                        .ok()
                        .map(|oid| (cur, oid))
                }
                _ => None,
            },
            Some(sp) if sp != branch_name && validate_short_ref_name(sp).is_ok() => {
                Self::rev_parse_commit_oid(&repo, &format!("refs/heads/{sp}"))
                    .ok()
                    .map(|oid| (sp.to_string(), oid))
            }
            Some(_) => None,
        };
        if let Some((parent, base_oid)) = resolved_parent {
            Self::set_stack_parent(&repo, branch_name, &parent, Some(&base_oid))?;
        } else {
            Self::clear_stack_metadata(&repo, branch_name)?;
        }
        Ok(())
    }

    /// Defense-in-depth branch protection for internal branch mutation helpers:
    /// refuses branches protected by `.waylode/ci.toml` `[land_queue]` (failing
    /// closed when `.waylode/ci.toml` is invalid or untrusted) or locked-in via
    /// `waylode.lockedBranch` / `gitpulse.lockedBranch` / `archive/`.
    fn enforce_branch_not_protected(
        repo: &Path,
        branch_name: &str,
        action: &str,
    ) -> Result<(), CommandError> {
        match crate::harness::branch_protection::branch_hold(repo, branch_name) {
            Some(hold) => {
                Err(format!("refusing to {action} '{branch_name}': {}", hold.reason).into())
            }
            None => Ok(()),
        }
    }

    /// Deletes a local branch after capturing its tip SHA.
    ///
    /// The tip is resolved **before** `git branch -d` / `-D` removes the ref,
    /// then written to the ledger as `before_ref` so either delete door
    /// (sidebar toast or ops cleanup) can restore with [`Self::create_branch`]
    /// after the in-memory Undo toast is gone. Returns that tip on success.
    pub fn delete_branch(
        repo_path: &str,
        branch_name: &str,
        force: bool,
    ) -> Result<String, CommandError> {
        Self::delete_branch_confirmed(repo_path, branch_name, force).map(|(tip, _)| tip)
    }

    /// Refuses unless `branch` is still at `landed`, the commit that was landed: a
    /// later one is on no other branch, and clearing up after the landing would take it.
    pub(crate) fn landed_branch_unmoved(
        repo: &Path,
        branch: &str,
        landed: &str,
    ) -> Result<(), CommandError> {
        let tip = git_text(
            repo,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )?;
        if tip.trim() == landed {
            return Ok(());
        }
        Err(CommandError::plain(format!(
            "{branch} has moved since it landed, so nothing of it was removed."
        )))
    }

    /// Deletes a branch that landed at `landed`, and only while it is still there. The
    /// caller has judged [`Self::delete_branch_argv`]. `Some` says where a commit is kept
    /// that was made between that check and the deletion.
    pub(crate) fn delete_landed_branch(
        repo_path: &str,
        branch: &str,
        force: bool,
        landed: &str,
    ) -> Result<Option<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::landed_branch_unmoved(&repo, branch, landed)?;
        let deleted = Self::delete_branch(repo_path, branch, force)?;
        Ok(keep_commit_made_since_landing(
            &repo, branch, landed, &deleted,
        ))
    }

    /// [`Self::delete_branch`], also saying whether the returned commit is the
    /// one Git said it deleted. `false` means that could not be read, and the
    /// commit is only where the branch was just before.
    pub(crate) fn delete_branch_confirmed(
        repo_path: &str,
        branch_name: &str,
        force: bool,
    ) -> Result<(String, bool), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::delete_branch_argv(branch_name, force)?;
        Self::enforce_branch_not_protected(
            &repo,
            branch_name,
            if force { "force-delete" } else { "delete" },
        )?;
        if force {
            // `-d` leaves these to git's own safety nets; `-D` bypasses them,
            // so the checks must be re-done server side.
            if is_default_branch(&repo, branch_name).map_err(|error| {
                error.wrap(|error| {
                    format!(
                        "refusing to force-delete '{branch_name}': could not tell whether it is the default branch: {error}"
                    )
                })
            })? {
                return Err(format!(
                    "refusing to force-delete '{branch_name}': it resolves to the repository's default branch"
                ).into());
            }
            if is_checked_out_in_any_worktree(&repo, branch_name)? {
                return Err(format!(
                    "refusing to force-delete '{branch_name}': it is checked out in a linked worktree"
                ).into());
            }
        }
        let all_meta = Self::read_stack_metadata(&repo)?;
        let deleted_parent = all_meta.get(branch_name).map(|m| m.parent_branch.clone());
        // Capture before the ref disappears — after `-d`/`-D` there is nothing
        // to rev-parse, and the Undo toast is not a durable store.
        let tip = git_text(&repo, &["rev-parse", &format!("refs/heads/{branch_name}")])?
            .trim()
            .to_string();
        validate_oid(&tip)?;
        let op_snapshot = Self::record_op_snapshot_under_repo_lock(
            &repo,
            repo_path,
            &format!(
                "git branch {} {branch_name}",
                if force { "-D" } else { "-d" }
            ),
        )?;
        let said = match git_text(&repo, &Self::argv_refs(&argv)[1..]) {
            Ok(said) => said,
            Err(err) => {
                Self::cleanup_unused_op_snapshot(&repo, &op_snapshot);
                return Err(err);
            }
        };
        Self::finish_op_snapshot(&repo, &op_snapshot);
        // A commit made between that read and the deletion went with the ref.
        let deleted = deleted_branch_tip(&repo, &said);
        let confirmed = deleted.is_some();
        let tip = deleted.unwrap_or(tip);
        if validate_short_ref_name(branch_name).is_ok() {
            Self::clear_stack_metadata(&repo, branch_name)?;
        }
        for (child, child_meta) in all_meta {
            if child == branch_name || child_meta.parent_branch != branch_name {
                continue;
            }
            if let Some(ref grandparent) = deleted_parent {
                if grandparent != &child {
                    Self::set_stack_entry(
                        &repo,
                        &child,
                        grandparent,
                        child_meta.base_oid.as_deref(),
                        child_meta.one_of_several,
                    )?;
                    continue;
                }
            }
            Self::clear_stack_metadata(&repo, &child)?;
        }
        // Journal only after a successful delete so a refused `-d` never claims
        // the branch is gone. The tip itself was resolved before the ref left.
        record_deleted_branch_tip(repo_path, branch_name, &tip, &argv);
        Ok((tip, confirmed))
    }

    pub fn rename_branch(
        repo_path: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::rename_branch_argv(old_name, new_name)?;
        Self::enforce_branch_not_protected(&repo, old_name, "rename")?;
        let all_meta = Self::read_stack_metadata(&repo)?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        if old_name != new_name {
            // `git branch -m` renames the ref only; move `<old>`'s persisted
            // stack entry in `<common_git_dir>/gitpulse/stacks.json` and
            // reparent any children pointing to `<old>`.
            for (child, child_meta) in &all_meta {
                if child == old_name {
                    continue;
                }
                if child_meta.parent_branch == old_name {
                    let base = child_meta.base_oid.as_deref();
                    Self::set_stack_entry(&repo, child, new_name, base, child_meta.one_of_several)?;
                }
            }
            if let Some(old_meta) = all_meta.get(old_name) {
                if old_meta.parent_branch != new_name {
                    Self::set_stack_entry(
                        &repo,
                        new_name,
                        &old_meta.parent_branch,
                        old_meta.base_oid.as_deref(),
                        old_meta.one_of_several,
                    )?;
                }
            }
            Self::clear_stack_metadata(&repo, old_name)?;
        }
        Ok(())
    }

    /// Sets or clears the remote branch `branch_name` tracks. Only the branch's
    /// configuration changes: no ref moves and nothing is fetched.
    pub fn set_upstream(
        repo_path: &str,
        branch_name: &str,
        upstream: Option<&str>,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::set_upstream_argv(branch_name, upstream)?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Ok(())
    }

    /// Force-moves an unchecked-out local branch to `target` via `git branch -f`,
    /// recording a pre-operation undo snapshot before acquiring `repo_mutation_lock`.
    ///
    /// Refuses branches checked out in the main or any linked worktree (directing
    /// callers to `Reset Branch Here`), clears stale stack metadata for the moved
    /// branch, and returns the branch's previous tip SHA so callers can offer an
    /// immediate undo action.
    pub fn force_move_branch(
        repo_path: &str,
        branch_name: &str,
        target: &str,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let argv = Self::force_move_branch_argv(branch_name, target)?;
        // A branch the owner kept (`waylode.lockedBranch`, `archive/`) or one of
        // the never-deleted trunk names is not rewritten by a click: its tip is
        // what the protection exists to keep. An unreadable locked-branch config
        // is an error from `check_branch_locked_in`, so this refuses rather than
        // guesses. Both refusals come before the snapshot, so a refused move
        // leaves no undo entry behind.
        if crate::engine::deadbranch::DEFAULT_PROTECTED_BRANCHES.contains(&branch_name) {
            return Err(format!(
                "Cannot force-move '{branch_name}': it is a protected branch. Use Reset Branch Here on a checkout of it instead."
            )
            .into());
        }
        if let Some(hold) = crate::harness::branch_protection::branch_hold(&repo, branch_name) {
            return Err(format!(
                "Cannot force-move '{branch_name}': {}. Use Reset Branch Here on a checkout of it instead.",
                hold.reason
            )
            .into());
        }
        // `record_op_snapshot` acquires `repo_mutation_lock` internally, so it
        // must run before we lock `repo_mutation_lock` to avoid deadlocking.
        let op_snapshot =
            Self::record_op_snapshot(repo_path, &argv.join(" "), None, None, &OpAsk::default())?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        if is_checked_out_in_any_worktree(&repo, branch_name)? {
            return Err(format!(
                "Cannot force-move '{branch_name}': it is checked out in a worktree. Use Reset Branch Here to move the checked-out branch."
            )
            .into());
        }
        let old_tip = git_text(
            &repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{branch_name}"),
            ],
        )?
        .trim()
        .to_string();
        validate_oid(&old_tip)?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Self::finish_op_snapshot(&repo, &op_snapshot);
        Self::clear_stack_metadata(&repo, branch_name)?;
        Ok(old_tip)
    }

    /// Creates and switches to an unborn orphan branch via `git switch --orphan`.
    ///
    /// Acquires `worktree_mutation_lock`, records a pre-operation undo snapshot
    /// before locking `repo_mutation_lock` (respecting the canonical
    /// `worktree_mutation_lock` -> `repo_mutation_lock` tier order), runs
    /// `git switch --orphan`, clears any stale stack metadata for `branch_name`,
    /// and returns the resulting [`CheckoutOutcome`].
    pub fn create_orphan_branch(
        repo_path: &str,
        branch_name: &str,
    ) -> Result<CheckoutOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let argv = Self::create_orphan_branch_argv(branch_name)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _wt_guard = _wt_lock.lock()?;
        // `record_op_snapshot` acquires `repo_mutation_lock` internally, so call
        // it while holding only `worktree_mutation_lock`.
        Self::record_op_snapshot(repo_path, &argv.join(" "), None, None, &OpAsk::default())?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = _repo_lock.lock()?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Self::clear_stack_metadata(&repo, branch_name)?;
        Self::checkout_outcome(&repo)
    }

    /// Applies a patch to the index if the file's entry is still the one the
    /// patch's diff was read from. The entry is read under the same lock, right
    /// before git runs, so no other Waylode write fits between; another program
    /// writing the index in that moment is not caught.
    pub fn apply_patch_to_index(
        repo_path: &str,
        patch_content: &str,
        shown: &IndexEntry,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let path = format!(":(literal){}", shown.path());
        shown.check(&git_text(
            &repo,
            &["ls-files", "--stage", "-z", "--", path.as_str()],
        )?)?;
        let argv = Self::apply_patch_to_index_argv();
        git_with_stdin(&repo, &argv[1..], patch_content.as_bytes())?;
        Ok(())
    }

    /// Applies a patch of one file to the working tree if the file's content is
    /// still the one `shown` names, as the diff's `index` line or
    /// `git hash-object` gives it. The content is read under the same lock,
    /// right before git runs; another program writing the file in that moment
    /// is not caught. Returns the id of the content it left, or `None` when
    /// that could not be read.
    pub fn apply_patch_to_worktree(
        repo_path: &str,
        path: &str,
        patch_content: &str,
        shown: &str,
        direction: PatchDirection,
    ) -> Result<Option<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let on_disk = sandbox_join(&repo, path)?;
        if !std::fs::symlink_metadata(&on_disk).is_ok_and(|meta| meta.is_file()) {
            return Err(format!("Nothing was changed: {path} is not an ordinary file now.").into());
        }
        let now = crate::engine::restore_loss::content_id(&repo, path, false)?;
        if !crate::diff::index_entry::names_blob(shown, &now) {
            return Err(format!(
                "Nothing was changed: {path} is no longer as it was. Open its diff again."
            )
            .into());
        }
        // Git writes the whole file again, through its filters and line endings.
        if crate::engine::stash::file_comes_back(&repo, path) != Some(true) {
            return Err(format!(
                "Nothing was changed: Git would write other parts of {path} differently too \
                 (its line endings or its Git filter)."
            )
            .into());
        }
        let argv = Self::apply_patch_to_worktree_argv(direction);
        git_with_stdin(&repo, &argv[1..], patch_content.as_bytes())?;
        Ok(crate::engine::restore_loss::content_id(&repo, path, false).ok())
    }

    /// Writes the patch of a discard to the object store, where it outlives the
    /// lines until Git prunes it, and returns its id.
    pub fn store_discard_patch(repo_path: &str, patch: &str) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let raw = git_with_stdin(&repo, &["hash-object", "-w", "--stdin"], patch.as_bytes())?;
        let oid = String::from_utf8_lossy(&raw).trim().to_string();
        validate_oid(&oid)?;
        Ok(oid)
    }

    /// Reads back a patch that [`Self::store_discard_patch`] wrote.
    pub fn read_discard_patch(repo_path: &str, oid: &str) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid(oid)?;
        git_text(&repo, &["cat-file", "blob", oid])
    }

    /// Discovers local `refs/heads/*` branches (excluding `original_branch`)
    /// whose tip commit falls in `onto_commit..original_head`, sorted
    /// deterministically by branch name.
    ///
    /// Refuses before any state is touched if any discovered stacked branch is
    /// currently checked out in another linked worktree, because `git branch -f`
    /// cannot move a branch checked out elsewhere.
    pub(crate) fn stacked_branches_in_rebase_range(
        repo: &Path,
        onto_commit: &str,
        original_head: &str,
        original_branch: Option<&str>,
    ) -> Result<Vec<(String, String)>, CommandError> {
        let range_oids: std::collections::HashSet<String> =
            read_rebase_range(repo, onto_commit, original_head)?
                .into_iter()
                .map(|c| c.id)
                .collect();
        if range_oids.is_empty() {
            return Ok(Vec::new());
        }

        let refs_out = git_text(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)\t%(objectname)",
                "refs/heads",
            ],
        )?;
        let mut stacked: Vec<(String, String)> = Vec::new();
        for line in refs_out.lines() {
            let Some((full_ref, oid)) = line.split_once('\t') else {
                continue;
            };
            let Some(branch) = full_ref.strip_prefix("refs/heads/") else {
                continue;
            };
            if original_branch == Some(branch) {
                continue;
            }
            if range_oids.contains(oid) {
                stacked.push((branch.to_string(), oid.to_string()));
            }
        }
        stacked.sort_by(|a, b| a.0.cmp(&b.0));

        if !stacked.is_empty() {
            let wt_out = git_text(repo, &["worktree", "list", "--porcelain"])?;
            let mut checked_out_branches: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            for line in wt_out.lines() {
                if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                    checked_out_branches.insert(branch);
                }
            }
            for (branch, _) in &stacked {
                if checked_out_branches.contains(branch.as_str()) {
                    return Err(format!(
                        "Cannot update stacked branch '{branch}' because it is checked out in another worktree"
                    )
                    .into());
                }
            }
        }

        Ok(stacked)
    }

    pub fn execute_rebase_sequence(
        repo_path: &str,
        onto_commit: &str,
        steps: &[RebaseStep],
    ) -> Result<RebaseOutcome, CommandError> {
        Self::execute_rebase_sequence_with_update_refs(repo_path, onto_commit, steps, false)
    }

    /// The `git rebase` [`Self::execute_rebase_sequence_with_update_refs`] runs,
    /// shared with the gate that judges it. `--no-ff` replays every pick, so
    /// each one is committed (and signed) by whoever runs the rebase.
    pub(crate) fn rebase_argv(onto_commit: &str, moves_stacked: bool) -> Vec<&str> {
        let mut argv = vec!["git", "rebase", "-i", "--no-ff"];
        if moves_stacked {
            argv.push("--update-refs");
        }
        argv.push(onto_commit);
        argv
    }

    /// Runs `steps` onto `onto_commit` as a native `git rebase -i`, optionally
    /// moving the local stacked branches in `onto_commit..HEAD` when
    /// `update_refs` is true.
    ///
    /// Everything that can be refused is refused before git starts. After that
    /// a conflict or an `edit` step leaves the rebase stopped, and everything
    /// left to do is git's own state: a terminal, or the app after a restart,
    /// continues or aborts it. Git moves the branch and the stacked branches
    /// only when the last step is done, so an abort finds them untouched.
    pub fn execute_rebase_sequence_with_update_refs(
        repo_path: &str,
        onto_commit: &str,
        steps: &[RebaseStep],
        update_refs: bool,
    ) -> Result<RebaseOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        validate_oid_or_revision(onto_commit)?;
        if steps.is_empty() {
            return Err("Rebase sequence is empty".into());
        }
        Self::refuse_fixture_identity(&repo, false)?;
        validate_rebase_plan(steps)?;
        for step in steps {
            validate_oid_or_revision(&step.commit_id)?;
        }

        let dirty = git_text(&repo, &["status", "--porcelain"])?;
        if !dirty.trim().is_empty() {
            return Err(
                "Working tree has uncommitted changes; commit or stash before rebasing".into(),
            );
        }

        // Git refuses these too, but in words that would read as this rebase
        // having stopped.
        if let Some(
            kind @ (OperationKind::Rebase
            | OperationKind::RebaseApply
            | OperationKind::ApplyMailbox),
        ) = crate::engine::repo_op::detect_kind(&repo)?
        {
            return Err(format!(
                "Cannot rebase while a {} is in progress; finish or abort it first",
                kind.label()
            )
            .into());
        }

        let original_head = git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
        // The rebase builds the branch from the steps alone, so a plan that
        // leaves a commit of onto..HEAD out would delete it from the branch,
        // and one that names a foreign or repeated commit would transplant or
        // duplicate it. Refuse before any state is touched.
        let resolved_step_oids =
            require_plan_covers_range(&repo, onto_commit, &original_head, steps)?;
        // A refused read is an error: taking it for "detached" would miss that
        // the branch itself is one of those the rebase moves.
        let original_branch = crate::engine::git_reader::head_branch(&repo)?;

        // Name the stacked branches and verify none are checked out in another
        // linked worktree BEFORE anything moves.
        let stacked_branches = if update_refs {
            Self::stacked_branches_in_rebase_range(
                &repo,
                onto_commit,
                &original_head,
                original_branch.as_deref(),
            )?
        } else {
            Vec::new()
        };

        // Git picks these inside one process, where the check every command
        // gets sees only `onto_commit`.
        let mut picked = vec!["cherry-pick"];
        picked.extend(resolved_step_oids.iter().map(String::as_str));
        crate::repository_trust::contained::before_git(&repo, &picked)?;

        let todo = rebase_todo(&repo, steps, &resolved_step_oids, &stacked_branches)?;
        let todo_file = RebaseTodoFile::write(&repo, &todo)?;
        let op_snapshot = Self::record_op_snapshot(
            repo_path,
            &format!("git rebase {onto_commit}"),
            None,
            None,
            &OpAsk::default(),
        )?;
        let argv = Self::rebase_argv(onto_commit, !stacked_branches.is_empty());
        let ran = git_rebase_with_todo(&repo, &argv[1..], &todo_file.path);

        // The exit status does not tell: an `edit` stops with success, a
        // conflict with failure, and a failure can also mean nothing started.
        let parked = match crate::engine::repo_op::detect(&repo) {
            Ok(parked) => parked.filter(|operation| operation.kind == OperationKind::Rebase),
            Err(unread) => return Err(ran.err().unwrap_or(unread)),
        };
        match (parked, ran) {
            (Some(operation), ran) => Ok(RebaseOutcome {
                status: RebaseOutcomeStatus::Paused,
                detail: ran
                    .err()
                    .filter(|_| operation.pause_reason.is_none())
                    .map(|error| error.message().to_string()),
                operation: Some(operation),
            }),
            (None, Ok(())) => {
                Self::finish_op_snapshot(&repo, &op_snapshot);
                Ok(RebaseOutcome {
                    status: RebaseOutcomeStatus::Completed,
                    operation: None,
                    detail: None,
                })
            }
            (None, Err(error)) => {
                Self::cleanup_unused_op_snapshot(&repo, &op_snapshot);
                Err(error)
            }
        }
    }

    /// A fetch nobody clicked: from the opt-in timer. Runs as background
    /// work, so the spawn gate sheds it under load instead of queueing it
    /// ahead of the user's own commands, and skips rather than waits when
    /// another git operation holds the repository.
    pub fn auto_fetch(repo_path: &str) -> Result<AutoFetchOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let skipped = |reason: &str| {
            Ok::<_, CommandError>(AutoFetchOutcome::Skipped {
                reason: reason.to_string(),
            })
        };
        let repo_lock = repo_mutation_lock(&repo);
        let _guard = match repo_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return skipped("another git operation is running in this repository")
            }
        };
        match with_background_processes(|| {
            without_credential_dialogs(&repo, || {
                git_with_timeout(&repo, &AUTO_FETCH_ARGV[1..], AUTO_FETCH_TIMEOUT)
            })
        }) {
            Ok(_) => Ok(AutoFetchOutcome::Fetched),
            Err(error)
                if is_deferred_under_load(error.message())
                    || is_slot_wait_timeout(error.message()) =>
            {
                skipped("the app is busy; deferred to the next interval")
            }
            // Whoever stopped it was waiting for the repository, not for this.
            Err(error) if error.kind() == IpcErrorKind::RemoteCancelled => {
                skipped("the fetch was cancelled")
            }
            Err(error) => Err(explain_remote_failure(error)),
        }
    }

    /// Builds the exact `git fetch` argv shared by the command gate and
    /// [`Self::fetch_with`], so what is judged is what is spawned.
    pub fn fetch_argv(remote: Option<&str>, options: &FetchOptions) -> Vec<String> {
        let mut argv = vec!["git".to_string(), "fetch".to_string()];
        if remote.is_none() {
            argv.push("--all".to_string());
        }
        let prune = options.prune.unwrap_or(remote.is_none()) || options.prune_tags;
        if prune {
            argv.push("--prune".to_string());
        }
        if options.tags {
            argv.push("--tags".to_string());
        }
        // Said either way: `fetch.pruneTags` or `remote.<name>.pruneTags` in
        // someone's git config would otherwise delete never-pushed tags on a
        // fetch that asked nobody.
        argv.push(
            if options.prune_tags {
                "--prune-tags"
            } else {
                "--no-prune-tags"
            }
            .to_string(),
        );
        if let Some(deepen) = options.deepen {
            argv.push("--deepen".to_string());
            argv.push(deepen.to_string());
        }
        if options.unshallow {
            argv.push("--unshallow".to_string());
        }
        if let Some(r) = remote {
            argv.push(r.to_string());
        }
        argv
    }

    /// Runs `git fetch` with explicit [`FetchOptions`] after validating them.
    pub fn fetch_with(
        repo_path: &str,
        remote: Option<&str>,
        options: &FetchOptions,
    ) -> Result<String, CommandError> {
        options.validate_for(remote)?;
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        if let Some(r) = remote {
            crate::engine::remotes::require_configured(&repo, r)?;
            validate_ref_name(r)?;
            options.require_confirmed_prune(&repo, r)?;
        }
        let argv = Self::fetch_argv(remote, options);
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        let mut output = git_text_network(&repo, &args).map_err(explain_remote_failure)?;
        sync_notes_alongside(
            &repo,
            remote,
            sync_provenance_notes_fetch_locked,
            &mut output,
        );
        Ok(output)
    }

    /// Reads the effective provenance configuration flags for a repository.
    pub fn provenance_config(repo_path: &str) -> Result<ProvenanceConfig, CommandError> {
        let repo = validate_repo(repo_path)?;
        Ok(ProvenanceConfig {
            provenance_trailers: provenance_trailers_enabled(&repo),
            provenance_notes_sync: provenance_notes_sync_enabled(&repo),
        })
    }

    /// Synchronizes `refs/notes/gitpulse/sessions` and
    /// `refs/notes/gitpulse/verification` with a configured remote.
    ///
    /// Only where the repository opted in ([`PROVENANCE_NOTES_SYNC_CONFIG_KEY`]),
    /// in either direction, and only with the repository's own remote
    /// ([`notes_sync_remote`]): `remote` may name it and nothing else. Every
    /// network command passes the command gate first. Pushing always fetches and
    /// merges remote notes first, and never forces.
    pub fn sync_provenance_notes(
        repo_path: &str,
        remote: Option<&str>,
        direction: NotesSyncDirection,
    ) -> Result<NotesSyncReport, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        if !provenance_notes_sync_enabled(&repo) {
            return Err(format!(
                "notes sync is off for this repository. `wl provenance config --notes-sync true` \
                 turns it on; with Manvi installed, run `git config --local \
                 {PROVENANCE_NOTES_SYNC_CONFIG_KEY} true` in your own terminal instead"
            )
            .into());
        }
        let remote_name = notes_sync_remote(&repo)?;
        if let Some(named) = remote.map(str::trim).filter(|named| *named != remote_name) {
            return Err(format!(
                "notes are synced with '{remote_name}' only, this repository's own remote, and \
                 not with {named:?}"
            )
            .into());
        }
        let report = match direction {
            NotesSyncDirection::Fetch => sync_provenance_notes_fetch_locked(&repo, &remote_name),
            NotesSyncDirection::Push => sync_provenance_notes_push_locked(&repo, &remote_name),
            NotesSyncDirection::Both => {
                let mut report = sync_provenance_notes_push_locked(&repo, &remote_name);
                report.direction = NotesSyncDirection::Both;
                report
            }
        };
        Ok(report)
    }

    pub fn fetch(repo_path: &str, remote: Option<&str>) -> Result<String, CommandError> {
        Self::fetch_with(repo_path, remote, &FetchOptions::default())
    }

    /// The line a confirmed commit-graph write runs, program included: the one
    /// builder the preview, the command gate and [`Self::commit_graph_write`]
    /// all read, so what was shown and judged is what is spawned.
    pub fn commit_graph_write_argv() -> HostCommand {
        HostCommand::literals(&COMMIT_GRAPH_WRITE_ARGV)
    }

    /// The preview of a commit-graph write: the exact argv, the common
    /// directory it writes under, and the state that makes it worth running.
    /// Refused (nothing to confirm) unless
    /// [`CommitGraphState::offers_write`](crate::storage::commit_graph::CommitGraphState::offers_write)
    /// holds, and on an untrusted repository. Reads files only.
    pub fn commit_graph_write_plan(repo_path: &str) -> Result<CommitGraphWritePlan, CommandError> {
        Self::commit_graph_write_plan_with(
            repo_path,
            crate::engine::git_cli::git_supports(COMMIT_GRAPH_CHANGED_PATHS_GIT),
        )
    }

    /// Why no commit-graph write may be offered or run in `repo`, or `Ok`. Fails
    /// closed: a git too old for `--changed-paths` (`git_supports` false, which
    /// also covers a git that could not be probed), and a partial clone, whose
    /// write would fetch every missing tree from the promisor remote. A partial
    /// check that could not be read refuses too.
    fn commit_graph_write_refusal(repo: &Path, git_supports: bool) -> Result<(), CommandError> {
        let (major, minor, _) = COMMIT_GRAPH_CHANGED_PATHS_GIT;
        if !git_supports {
            return Err(format!(
                "A commit-graph write needs Git {major}.{minor} or newer (for --changed-paths), \
                 or the installed Git could not be checked; update Git to use it"
            )
            .into());
        }
        match crate::engine::provenance::is_partial_clone(repo) {
            Ok(false) => Ok(()),
            Ok(true) => Err(
                "This is a partial clone: a commit-graph write would fetch the missing trees \
                 from its remote, so it is not offered"
                    .to_string()
                    .into(),
            ),
            Err(error) => Err(error.wrap(|error| {
                format!(
                    "Could not tell whether this is a partial clone, so no commit-graph write is \
                 offered: {error}"
                )
            })),
        }
    }

    /// [`Self::commit_graph_write_plan`] with the git capability answer given,
    /// so a test can stand in an old git.
    pub(crate) fn commit_graph_write_plan_with(
        repo_path: &str,
        git_supports: bool,
    ) -> Result<CommitGraphWritePlan, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::commit_graph_write_refusal(&repo, git_supports)?;
        let (private, common) = crate::repository_trust::git_directories(&repo)?;
        if commit_graph_write_running(&common) {
            return Err(
                "A commit-graph write is already running in this repository; stop it from the \
                 Storage panel or wait for it to finish"
                    .to_string()
                    .into(),
            );
        }
        let report = crate::storage::commit_graph::inspect(&repo, &private, &common);
        if !report.state.offers_write() {
            return Err(format!(
                "No commit-graph write is offered here: the commit-graph state is {:?}{}",
                report.state,
                report
                    .note
                    .as_deref()
                    .map(|note| format!(" ({note})"))
                    .unwrap_or_default()
            )
            .into());
        }
        Ok(CommitGraphWritePlan {
            argv: Self::commit_graph_write_argv().to_vec(),
            common_dir: common.to_string_lossy().into_owned(),
            state: report.state,
            timeout_secs: COMMIT_GRAPH_WRITE_TIMEOUT.as_secs(),
        })
    }

    /// Stops the commit-graph write running in this repository's common
    /// directory. `Ok(true)` when it was running and has been asked to stop.
    /// `Ok(false)` when none is registered yet: the stop is then remembered for
    /// [`COMMIT_GRAPH_STOP_INTENT_LIFETIME`] and honoured by a write that
    /// registers within it, so a Stop sent in the window between the click and
    /// the registration is not lost, and the UI can ask again.
    pub fn commit_graph_write_cancel(repo_path: &str) -> Result<bool, CommandError> {
        let repo = validate_repo(repo_path)?;
        let (_, common) = crate::repository_trust::git_directories(&repo)?;
        let flags = commit_graph_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(flag) = flags.get(&common) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(true);
        }
        // Recorded under the flags lock, so a write cannot register between
        // the lookup above and this insert and miss the stop.
        commit_graph_stop_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(common, std::time::Instant::now());
        Ok(false)
    }

    /// Writes the repository's commit-graph, once the person has confirmed the
    /// previewed `confirmed` argv. The only caller is `cmd_commit_graph_write`,
    /// which judges that same argv first.
    ///
    /// Bounded by [`COMMIT_GRAPH_WRITE_TIMEOUT`], cancellable through
    /// [`Self::commit_graph_write_cancel`], and one per common directory: a
    /// click that arrives while a write runs joins it and reports its result.
    pub fn commit_graph_write(
        repo_path: &str,
        confirmed: &[String],
    ) -> Result<CommitGraphWriteOutcome, CommandError> {
        Self::commit_graph_write_checked(
            repo_path,
            confirmed,
            crate::engine::git_cli::git_supports(COMMIT_GRAPH_CHANGED_PATHS_GIT),
        )
    }

    /// [`Self::commit_graph_write`] with the git capability answer given, so a
    /// test can stand in an old git. The refusals the plan makes are made again
    /// here: the writer is the owner of what may run, not the preview.
    pub(crate) fn commit_graph_write_checked(
        repo_path: &str,
        confirmed: &[String],
        git_supports: bool,
    ) -> Result<CommitGraphWriteOutcome, CommandError> {
        let argv = Self::commit_graph_write_argv();
        if confirmed != &*argv {
            return Err(format!(
                "The confirmed command `{}` is not the commit-graph write `{}`; nothing ran",
                confirmed.join(" "),
                argv.join(" ")
            )
            .into());
        }
        let repo = validate_repo(repo_path)?;
        Self::commit_graph_write_refusal(&repo, git_supports)?;
        Self::commit_graph_write_within(repo_path, &argv, COMMIT_GRAPH_WRITE_TIMEOUT)
    }

    /// The write itself, under `timeout`: `argv` is already the confirmed
    /// [`Self::commit_graph_write_argv`] line.
    fn commit_graph_write_within(
        repo_path: &str,
        argv: &[String],
        timeout: std::time::Duration,
    ) -> Result<CommitGraphWriteOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let (private, common) = crate::repository_trust::git_directories(&repo)?;
        let ran = std::cell::Cell::new(false);
        let mut answer = commit_graph_flights().run(common.clone(), || {
            ran.set(true);
            Self::commit_graph_write_run(&repo, &private, &common, argv, timeout)
        });
        if let (false, Ok(outcome)) = (ran.get(), answer.as_mut()) {
            outcome.joined = true;
        }
        answer
    }

    fn commit_graph_write_run(
        repo: &Path,
        private: &Path,
        common: &Path,
        argv: &[String],
        timeout: std::time::Duration,
    ) -> CommitGraphFlight {
        use crate::storage::commit_graph::inspect;
        let finished = |cancelled: bool, started: std::time::Instant| CommitGraphWriteOutcome {
            cancelled,
            joined: false,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            report: inspect(repo, private, common),
            note: None,
        };
        let started = std::time::Instant::now();
        // A click that queued behind a finished write has nothing left to do.
        if !inspect(repo, private, common).state.offers_write() {
            return Ok(finished(false, started));
        }
        let held = commit_graph_locks(common);
        if !held.is_empty() {
            return Err(format!(
                "Another git process holds, or a stopped one left behind, {}",
                commit_graph_lock_remedy(&held)
            )
            .into());
        }
        let (_registered, flag) = CancelRegistration::register(common);
        let stop = Arc::clone(&flag);
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        // The write reads trees, so a promisor remote would be asked for the
        // missing ones; the plan refuses a partial clone and this is the
        // second fence.
        let run = crate::engine::git_cli::without_lazy_fetch(|| {
            crate::engine::git_cli::git_observed(
                repo,
                &args,
                timeout,
                COMMIT_GRAPH_WRITE_OUTPUT_CAP,
                &mut CommitGraphCancel(flag),
            )
        });
        // A lock still on disk after a stopped or failed write is reported,
        // never deleted: git removes its own lock when asked to stop (the
        // runner asks, waits, and only then kills), and one that survives a
        // kill may be another git's, so only a person can say it is stale.
        let lock_note = || match commit_graph_locks(common) {
            locks if locks.is_empty() => None,
            locks => Some(format!(
                "A lock file remains: {}",
                commit_graph_lock_remedy(&locks)
            )),
        };
        let with_lock = |message: String| match lock_note() {
            Some(note) => format!("{message}. {note}"),
            None => message,
        };
        let (outcome, journal) = match run {
            // The graph is what the person asked for. A stop that raced git's
            // publish (git exited 0, or was stopped after it renamed the graph
            // into place) is a finished write, not "nothing was written".
            Ok(run)
                if run.cancelled
                    && (run.status_code == 0
                        || !inspect(repo, private, common).state.offers_write()) =>
            {
                (Ok(finished(false, started)), "written")
            }
            Ok(run) if run.cancelled => {
                let mut stopped = finished(true, started);
                stopped.note = lock_note();
                (Ok(stopped), "cancelled")
            }
            // A deadline is a finished run that git did not: its message is
            // the same sentence a timeout error carries.
            Ok(crate::engine::process::BoundedRun {
                incomplete: Some(crate::engine::process::Incomplete::Deadline { message, .. }),
                ..
            }) => (Err(with_lock(message).into()), "timed_out"),
            Ok(run) if run.success => (Ok(finished(false, started)), "written"),
            Ok(run) => (
                Err(with_lock(format!(
                    "git commit-graph write failed: {}",
                    crate::engine::process::byte_tail(&run.stderr, 400).trim()
                ))
                .into()),
                "failed",
            ),
            // Stopped while still waiting for a process slot: nothing was
            // spawned, and the person's stop is the answer, not a failure.
            Err(error)
                if stop.load(std::sync::atomic::Ordering::SeqCst)
                    && !crate::engine::process::is_timed_out(error.message()) =>
            {
                (Ok(finished(true, started)), "cancelled")
            }
            Err(error) => {
                let journal = if crate::engine::process::is_timed_out(error.message()) {
                    "timed_out"
                } else {
                    "failed"
                };
                (Err(error.wrap(|e| with_lock(e.to_string()))), journal)
            }
        };
        record_commit_graph_write(repo, common, argv, journal, started.elapsed());
        outcome
    }

    /// Git's arguments (no program) for a pull. Shared by the gate and
    /// [`Self::pull`]. A branch is only named after a remote; git reads a lone
    /// word as the remote, so a branch without one is dropped rather than misread.
    pub fn pull_argv<'a>(
        remote: Option<&'a str>,
        branch: Option<&'a str>,
        options: PullOptions,
    ) -> Vec<&'a str> {
        let mut argv = vec!["pull"];
        if options.ff_only {
            argv.push("--ff-only");
        }
        match options.rebase {
            Some(true) => argv.push("--rebase"),
            Some(false) => argv.push("--no-rebase"),
            None => {}
        }
        if options.autostash {
            argv.push("--autostash");
        }
        if let Some(remote) = remote {
            argv.push(remote);
            argv.extend(branch);
        }
        argv
    }

    /// The argv (after `git`) a pull of `branch` runs, resolved once so the gate
    /// judges exactly what [`Self::pull_planned`] executes.
    ///
    /// `git pull` only ever updates the branch HEAD is on. Naming another branch
    /// without a remote therefore fast-forwards that branch from its own upstream
    /// with a non-forced fetch refspec, and leaves HEAD and the working tree alone.
    /// Everything else is [`Self::pull_argv`].
    pub fn plan_pull(
        repo_path: &str,
        remote: Option<&str>,
        branch: Option<&str>,
        options: PullOptions,
    ) -> Result<Vec<String>, CommandError> {
        if options.ff_only && options.rebase.is_some() {
            return Err(
                "A fast-forward only pull neither rebases nor merges, so it can't be combined \
                 with either."
                    .into(),
            );
        }
        let repo = validate_repo(repo_path)?;
        if let Some(remote) = remote {
            crate::engine::remotes::require_configured(&repo, remote)?;
        }
        for name in remote.into_iter().chain(branch) {
            validate_agent_ref_name(name)?;
        }
        if let (None, Some(name)) = (remote, branch) {
            if read_head_branch(&repo)?.as_deref() != Some(name) {
                return plan_branch_fast_forward(&repo, name);
            }
        }
        Ok(Self::pull_argv(remote, branch, options)
            .into_iter()
            .map(String::from)
            .collect())
    }

    pub fn pull(
        repo_path: &str,
        remote: Option<&str>,
        branch: Option<&str>,
        options: PullOptions,
    ) -> Result<String, CommandError> {
        Self::pull_planned(
            repo_path,
            &Self::plan_pull(repo_path, remote, branch, options)?,
        )
    }

    /// Refuses a pull or a merge that would stash first, where that stash would
    /// delete something. The person's autostash setting is left as it is, and
    /// is read by the same Git in the same environment as the command.
    pub(crate) fn refuse_autostash_loss(
        repo: &Path,
        how: Autostash,
        nothing: &str,
    ) -> Result<(), CommandError> {
        if !autostash_is_on(repo, how)? {
            return Ok(());
        }
        Self::refuse_stash_loss(repo, nothing)
    }

    /// [`Self::refuse_autostash_loss`] where a stash is made whatever is set.
    fn refuse_stash_loss(repo: &Path, nothing: &str) -> Result<(), CommandError> {
        // A stash made on the way lands on what a symbolic list points at.
        crate::engine::stash::refuse_symbolic_list(repo)
            .map_err(|e| e.wrap(|why| format!("{nothing}. Autostash is on. {why}")))?;
        crate::engine::stash::changed_places(repo, &[])
            .map_err(|e| e.wrap(|why| format!("{nothing}. With autostash on, {why}")))
    }

    /// Runs an argv [`Self::plan_pull`] made.
    pub fn pull_planned(repo_path: &str, args: &[String]) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        // Canonical lock order: per-worktree lock before common-directory lock.
        let _wt_lock = worktree_mutation_lock(&repo);
        let _wt_guard = _wt_lock.lock()?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let pulls = args.first() == Some(&"pull");
        let autostash = pulls && args.contains(&"--autostash");
        if pulls {
            // A pull that does not fast-forward records a merge or replays local
            // commits, and either one writes the configured identity.
            Self::refuse_fixture_identity(&repo, false)?;
            let rebase = args.iter().rev().find_map(|arg| match *arg {
                "--rebase" => Some(true),
                "--no-rebase" => Some(false),
                _ => None,
            });
            if autostash {
                Self::refuse_stash_loss(&repo, "Nothing was pulled")?;
            } else {
                Self::refuse_autostash_loss(
                    &repo,
                    Autostash::Pull { rebase },
                    "Nothing was pulled",
                )?;
            }
        }
        let stashed_before = if autostash {
            crate::engine::stash::tip(&repo)?
        } else {
            None
        };
        let mut output = git_text_network(&repo, &args)
            .map_err(explain_remote_failure)
            // Whatever the arguments say: the configuration can ask for an
            // autostash too.
            .map_err(|e| {
                if pulls {
                    crate::engine::stash::keep_autostash(&repo, e)
                } else {
                    e
                }
            })?;
        // An autostash that applied cleanly leaves no entry behind.
        if autostash && crate::engine::stash::tip(&repo).is_ok_and(|now| now != stashed_before) {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(AUTOSTASH_KEPT);
        }
        Ok(output)
    }

    /// `pull.rebase` as configured for `repo` (`true`, `false`, `merges`,
    /// `interactive`), or `None` when unset — git then merges.
    pub fn pull_rebase_config(repo_path: &str) -> Result<Option<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::config_value(&repo, "pull.rebase")
    }

    /// Maximum size of `$GIT_COMMON_DIR/info/exclude` read or written through
    /// the UI (1 MiB, matching `devmap::init::EXCLUDE_READ_CAP`).
    pub const GIT_EXCLUDE_CAP: usize = 1024 * 1024;

    /// Maximum byte length for a local Git config value written through the UI.
    const MAX_CONFIG_VALUE_BYTES: usize = 4096;

    /// The only local Git config keys the repository panel may set or unset,
    /// each with the values it may write (`None`: validated free text).
    ///
    /// An allowlist, not a denylist: Git keeps adding keys that run a program
    /// (`core.alternateRefsCommand`, `pager.<cmd>`, `interactive.diffFilter`,
    /// `gpg.ssh.defaultKeyCommand`, `<tool>.path`, `submodule.<name>.update`)
    /// or that redirect a remote and the credentials sent to it
    /// (`remote.<name>.url`, `url.<base>.insteadOf`, `http.proxy`,
    /// `protocol.<name>.allow`), and a list of known-bad keys misses the next
    /// one. Every key here names no program and changes no transport, so a
    /// write through this panel can never make Git run code or move where it
    /// connects. Locked-in branch keys (`waylode.lockedBranch`) are not here
    /// either: unsetting one would strip a branch's protection.
    pub const REPO_CONFIG_EDITABLE: &[(&str, Option<&[&str]>)] = &[
        (
            "pull.rebase",
            Some(&["true", "false", "merges", "interactive"]),
        ),
        ("fetch.prune", Some(&["true", "false"])),
        ("core.autocrlf", Some(&["true", "false", "input"])),
        ("rerere.enabled", Some(&["true", "false"])),
        ("user.name", None),
        ("user.email", None),
        ("waylode.provenanceTrailers", Some(&["true", "false"])),
        ("waylode.provenanceNotesSync", Some(&["true", "false"])),
    ];

    /// Validates a Git config key for local editing against
    /// [`Self::REPO_CONFIG_EDITABLE`] and returns its canonical spelling.
    /// Every other key is refused before any Git process starts.
    pub fn validate_repo_config_key(raw_key: &str) -> Result<String, CommandError> {
        let key = raw_key.trim();
        if key.is_empty() || key.len() > 256 {
            return Err("Config key must be between 1 and 256 characters".into());
        }
        if !key.is_ascii() || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("Config key cannot contain whitespace or control characters".into());
        }
        match Self::REPO_CONFIG_EDITABLE
            .iter()
            .find(|(allowed, _)| allowed.eq_ignore_ascii_case(key))
        {
            Some((allowed, _)) => Ok((*allowed).to_string()),
            None => Err(format!(
                "Editing `{key}` is not permitted from the UI: only {} can be changed here",
                Self::REPO_CONFIG_EDITABLE
                    .iter()
                    .map(|(k, _)| *k)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into()),
        }
    }

    /// Validates a local Git config value before it is passed to `git config`:
    /// an enumerated key takes only one of its listed values, and
    /// `user.name` / `user.email` take a bounded printable name or address.
    pub fn validate_repo_config_value(key: &str, value: &str) -> Result<String, CommandError> {
        if value.len() > Self::MAX_CONFIG_VALUE_BYTES {
            return Err(format!(
                "Config value exceeds {} byte limit",
                Self::MAX_CONFIG_VALUE_BYTES
            )
            .into());
        }
        if value.chars().any(char::is_control) {
            return Err("Config value cannot contain control characters".into());
        }
        let key = Self::validate_repo_config_key(key)?;
        let allowed_values = Self::REPO_CONFIG_EDITABLE
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, values)| *values);
        if let Some(values) = allowed_values {
            let trimmed = value.trim();
            return match values.iter().find(|v| **v == trimmed) {
                Some(v) => Ok((*v).to_string()),
                None => Err(format!("{key} must be one of: {}", values.join(", ")).into()),
            };
        }
        if key == "user.name" {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                return Err("Enter a name of 1 to 256 printable characters".into());
            }
            if trimmed.contains(['<', '>']) {
                return Err("A name cannot contain < or >".into());
            }
            return Ok(trimmed.to_string());
        }
        if key == "user.email" {
            let trimmed = value.trim();
            let valid_email = trimmed.len() <= 320
                && !trimmed
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || c == '<' || c == '>')
                && trimmed
                    .rsplit_once('@')
                    .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty());
            if !valid_email {
                return Err("Enter an email address such as you@example.org".into());
            }
            return Ok(trimmed.to_string());
        }
        // An editable key with neither a value list nor a validator above is a
        // table entry nobody finished: refuse it rather than write free text.
        Err(format!("{key} has no value validator").into())
    }

    /// Exact argv [`Self::set_repo_config_value`] runs, shared with the policy gate.
    pub fn set_repo_config_argv(key: &str, value: &str) -> HostCommand {
        HostCommand::git(["config", "--local"])
            .setting(key)
            .setting(value)
    }

    /// Exact argv [`Self::unset_repo_config_value`] runs, shared with the policy gate.
    pub fn unset_repo_config_argv(key: &str) -> HostCommand {
        HostCommand::git(["config", "--local", "--unset-all"]).setting(key)
    }

    /// Effective Git configuration entries for the keys the panel edits
    /// ([`Self::REPO_CONFIG_EDITABLE`]), with their scopes.
    ///
    /// Only those keys cross IPC. The full `git config --list` also carries
    /// every scope's remote URLs (which can embed a token), `http.*.extraheader`
    /// authorization headers and credential settings; the webview reads none of
    /// them, so none of them leave the backend.
    pub fn list_repo_config(repo_path: &str) -> Result<Vec<ConfigEntry>, CommandError> {
        let repo = validate_repo(repo_path)?;
        let mut entries = config_entries_fresh(&repo)?;
        entries.retain(|entry| {
            Self::REPO_CONFIG_EDITABLE
                .iter()
                .any(|(key, _)| entry.key.eq_ignore_ascii_case(key))
        });
        Ok(entries)
    }

    /// Sets a validated local Git config key under the repository mutation lock.
    pub fn set_repo_config_value(
        repo_path: &str,
        key: &str,
        value: &str,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let key = Self::validate_repo_config_key(key)?;
        let value = Self::validate_repo_config_value(&key, value)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::set_repo_config_argv(&key, &value);
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        git_text(&repo, &args)?;
        Ok(())
    }

    /// Unsets a validated local Git config key under the repository mutation lock.
    /// Treats an already-unset key (exit code 5) as a no-op.
    pub fn unset_repo_config_value(repo_path: &str, key: &str) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let key = Self::validate_repo_config_key(key)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::unset_repo_config_argv(&key);
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        let run = git_captured(&repo, &args)?;
        match run.status_code {
            0 | 5 => Ok(()),
            code => Err(format!(
                "git config --local --unset-all {key} exited {code}: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into()),
        }
    }

    /// Reads `$GIT_COMMON_DIR/info/exclude`, returning empty text when absent.
    /// Refuses symlinks, files over [`Self::GIT_EXCLUDE_CAP`], and non-UTF-8 content
    /// without truncating or modifying the file.
    pub fn read_git_exclude(repo_path: &str) -> Result<String, CommandError> {
        use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
        let repo = validate_repo(repo_path)?;
        let common = resolve_git_common_dir(&repo)?;
        let info_dir = common.join("info");
        match std::fs::symlink_metadata(&info_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(format!(
                    "Refusing {} because it is not a real directory",
                    info_dir.display()
                )
                .into());
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(String::new());
            }
            Err(err) => {
                return Err(format!("Failed to stat {}: {err}", info_dir.display()).into());
            }
        }
        let exclude = info_dir.join("exclude");
        let buf = match read_bounded_nofollow(&exclude, Self::GIT_EXCLUDE_CAP) {
            Ok(buf) => buf,
            Err(BoundedRead::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(String::new());
            }
            Err(BoundedRead::NotRegular) => {
                return Err(
                    format!("Refusing non-regular exclude file {}", exclude.display()).into(),
                );
            }
            Err(BoundedRead::TooLarge | BoundedRead::Grew) => {
                return Err(format!(
                    "{} exceeds {} byte limit; edit it outside Waylode to avoid truncation",
                    exclude.display(),
                    Self::GIT_EXCLUDE_CAP
                )
                .into());
            }
            Err(BoundedRead::Io(err)) => {
                #[cfg(unix)]
                if err.raw_os_error() == Some(libc::ELOOP) {
                    return Err(
                        format!("Refusing symlinked exclude file {}", exclude.display()).into(),
                    );
                }
                return Err(format!("Failed to read {}: {err}", exclude.display()).into());
            }
        };
        String::from_utf8(buf).map_err(|_| {
            CommandError::from(format!(
                "{} is not valid UTF-8; edit it outside Waylode to avoid corrupting it",
                exclude.display()
            ))
        })
    }

    /// Atomically writes `$GIT_COMMON_DIR/info/exclude` under the repository
    /// mutation lock, creating `info/` if missing and refusing symlinks or
    /// payloads exceeding [`Self::GIT_EXCLUDE_CAP`].
    pub fn write_git_exclude(repo_path: &str, content: &str) -> Result<(), CommandError> {
        use std::io::Write;
        static NEXT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if content.len() > Self::GIT_EXCLUDE_CAP {
            return Err(format!(
                "Exclude content exceeds {} byte limit",
                Self::GIT_EXCLUDE_CAP
            )
            .into());
        }
        let repo = validate_repo(repo_path)?;
        let common = resolve_git_common_dir(&repo)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let info_dir = common.join("info");
        match std::fs::symlink_metadata(&info_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(format!(
                    "Refusing {} because it is not a real directory",
                    info_dir.display()
                )
                .into());
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&info_dir).map_err(|e| {
                    CommandError::from(format!("Failed to create {}: {e}", info_dir.display()))
                })?;
            }
            Err(err) => {
                return Err(format!("Failed to stat {}: {err}", info_dir.display()).into());
            }
        }
        let exclude = info_dir.join("exclude");
        if let Ok(meta) = std::fs::symlink_metadata(&exclude) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(
                    format!("Refusing non-regular exclude file {}", exclude.display()).into(),
                );
            }
        }
        let seq = NEXT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = info_dir.join(format!("exclude.{}.{seq}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = options.open(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, &exclude)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed to write {}: {err}", exclude.display()).into());
        }
        Ok(())
    }

    /// The file operation [`Self::add_to_gitignore`] will perform.
    pub fn gitignore_file_op(repo_path: &str) -> Result<&'static str, CommandError> {
        let repo = validate_repo(repo_path)?;
        Ok(
            if std::fs::symlink_metadata(repo.join(".gitignore")).is_ok() {
                "modify"
            } else {
                "create"
            },
        )
    }

    /// Adds `pattern` as the last line of the `.gitignore` at the root of the
    /// checkout, making the file if there is none. Every other byte stays, and
    /// the file's own line ending is used. `false` when the line is there
    /// already, and nothing was written.
    ///
    /// The pattern is one ignore rule as Git reads it: a comment, a rule that
    /// un-ignores and anything longer than one line are refused.
    pub fn add_to_gitignore(repo_path: &str, pattern: &str) -> Result<bool, CommandError> {
        if pattern.chars().any(char::is_control) {
            return Err("An ignore rule is one line of plain text".into());
        }
        if pattern.trim_matches(['/', ' ']).is_empty() || pattern.starts_with(['#', '!']) {
            return Err(format!("Not a rule that ignores a file: {pattern:?}").into());
        }
        if pattern.len() > 4096 {
            return Err("The ignore rule is longer than 4096 bytes".into());
        }
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let dest = crate::engine::git_cli::sandbox_join_write_entry(&repo, ".gitignore")?;
        // Git does not follow a linked `.gitignore`.
        if std::fs::symlink_metadata(&dest).is_ok_and(|meta| !meta.is_file()) {
            return Err(".gitignore is not an ordinary file, so nothing was added to it".into());
        }
        let mut present = false;
        let written =
            crate::diff::write_regular_expecting(&dest, crate::diff::Expect::Any, |existing| {
                let mut bytes = existing.unwrap_or_default().to_vec();
                present = bytes
                    .split(|byte| *byte == b'\n')
                    .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == pattern.as_bytes());
                if present {
                    return Err("already there".to_string());
                }
                let ending: &[u8] = if bytes.windows(2).any(|two| two == b"\r\n") {
                    b"\r\n"
                } else {
                    b"\n"
                };
                if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                    bytes.extend_from_slice(ending);
                }
                bytes.extend_from_slice(pattern.as_bytes());
                bytes.extend_from_slice(ending);
                Ok(bytes)
            });
        if present {
            return Ok(false);
        }
        written.map(|_| true).map_err(|failure| {
            crate::engine::git_cli::FileWriteError::from_failure(failure, ".gitignore", None)
                .to_string()
                .into()
        })
    }

    /// Arguments after `git` for a push. The command gate judges this exact
    /// argv; [`Self::push_planned`] executes it, so a missing upstream cannot
    /// be judged as a bare `git push` and then run as `git push -u …`.
    pub fn plan_push(
        repo_path: &str,
        remote: Option<&str>,
        branch: Option<&str>,
        force: bool,
    ) -> Result<Vec<String>, CommandError> {
        Self::plan_push_with_options(repo_path, remote, branch, force, PushOptions::default())
    }

    /// [`Self::plan_push`] with the flags a person chose for this push. They
    /// never change where it goes: the destination rules are the same.
    pub fn plan_push_with_options(
        repo_path: &str,
        remote: Option<&str>,
        branch: Option<&str>,
        force: bool,
        options: PushOptions,
    ) -> Result<Vec<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        plan_push_argv(&repo, remote, branch, force, options)
    }

    /// Where a push of `branch` goes when no remote is named. Read-only: it is
    /// what a person is asked about before [`Self::plan_confirmed_push`].
    pub fn push_destination(
        repo_path: &str,
        branch: &str,
    ) -> Result<PushDestination, CommandError> {
        let repo = validate_repo(repo_path)?;
        branch_push_destination(&repo, branch)
    }

    /// Where [`Self::plan_push`] sends `branch` when no remote is named and
    /// nobody was asked; refused whenever that push is. Read-only.
    pub fn unconfirmed_push_destination(
        repo_path: &str,
        branch: &str,
    ) -> Result<PushDestination, CommandError> {
        let repo = validate_repo(repo_path)?;
        let remote = unconfirmed_push_remote(&repo, branch)?;
        crate::engine::remotes::push_destination(&repo, &remote)
    }

    /// Where [`Self::plan_push`] sends `branch` when `remote` is named, as a force
    /// push names it; refused whenever that push is. Read-only.
    pub fn named_push_destination(
        repo_path: &str,
        remote: &str,
        branch: &str,
    ) -> Result<PushDestination, CommandError> {
        let repo = validate_repo(repo_path)?;
        check_named_push(&repo, remote, branch)?;
        crate::engine::remotes::push_destination(&repo, remote)
    }

    /// [`Self::plan_push`] of `branch` to the destination a person agreed to,
    /// refused when it goes anywhere else by now.
    pub fn plan_confirmed_push(
        repo_path: &str,
        branch: &str,
        confirmed: &PushDestination,
    ) -> Result<Vec<String>, CommandError> {
        let repo = validate_repo(repo_path)?;
        push_destination_argv(&repo, branch, confirmed)
    }

    pub fn push(
        repo_path: &str,
        remote: Option<&str>,
        branch: Option<&str>,
        force: bool,
    ) -> Result<String, CommandError> {
        let args = Self::plan_push(repo_path, remote, branch, force)?;
        Self::push_planned(repo_path, &args)
    }

    /// Runs a previously planned `push` argv. Refuses anything other than
    /// the exact `--force-with-lease --force-if-includes` pair, `-u`, the
    /// safe push flags (`--follow-tags`, `--atomic`), and validated ref names
    /// so a caller cannot smuggle `--force`, a lease with an explicit expected
    /// value, or a lease without the includes check past the contract.
    pub fn push_planned(repo_path: &str, args: &[String]) -> Result<String, CommandError> {
        Self::push_planned_with_policy(repo_path, args, SecretPolicy::Enforce)
    }

    /// [`Self::push_planned`], with the secret scan of the commits the push
    /// would send run under the repository lock just before it.
    /// [`SecretPolicy::HumanOverride`] lets through what a person was shown,
    /// and only the "Push anyway" button reaches it.
    pub fn push_planned_with_policy(
        repo_path: &str,
        args: &[String],
        secrets: SecretPolicy,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _skip = crate::hooks::git_hooks::skip_for_override(&secrets);
        if args.first().map(String::as_str) != Some("push") {
            return Err("internal: planned push argv must start with push".into());
        }
        let mut forced = [false; 2];
        let mut safe_flags = [false; 2];
        for arg in args.iter().skip(1) {
            if arg == "-u" {
                continue;
            }
            if let Some(slot) = FORCE_PUSH_FLAGS.iter().position(|flag| arg == flag) {
                if std::mem::replace(&mut forced[slot], true) {
                    return Err(format!("Duplicate push flag {arg}").into());
                }
                continue;
            }
            if let Some(slot) = SAFE_PUSH_FLAGS.iter().position(|flag| arg == flag) {
                if std::mem::replace(&mut safe_flags[slot], true) {
                    return Err(format!("Duplicate push flag {arg}").into());
                }
                continue;
            }
            validate_agent_ref_name(arg)?;
        }
        if forced[0] != forced[1] {
            return Err(
                "A forced push carries --force-with-lease and --force-if-includes together, \
                 or neither"
                    .into(),
            );
        }
        if forced[0] {
            require_force_if_includes(&crate::engine::git_cli::git_preflight())?;
        }
        // Positionals are `<remote> [<branch>]`. The branch slot is a plain
        // branch name: git reads `+x` and `src:dst` there as refspecs, and
        // `+` is a per-ref force with no lease.
        for branch in args
            .iter()
            .skip(1)
            .filter(|arg| !is_push_flag(arg.as_str()))
            .skip(1)
        {
            validate_push_branch(branch)?;
        }
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        // The first word that is not a flag is git's repository slot. It is
        // re-checked here, under the lock, so a planned argv that was edited
        // or went stale between plan and run cannot reach an unconfigured
        // repository.
        let mut positionals = args
            .iter()
            .skip(1)
            .filter(|arg| !is_push_flag(arg.as_str()))
            .map(String::as_str);
        let (repository, branch) = (positionals.next(), positionals.next());
        if let Some(repository) = repository {
            crate::engine::remotes::require_configured(&repo, repository)?;
        }
        let sent = if args.iter().any(|arg| arg == "--follow-tags") {
            PushRefs::BranchFollowingTags(branch)
        } else {
            PushRefs::Branch(branch)
        };
        guard_pushed_secrets(&repo, repository, sent, secrets)?;
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut output = git_text_network(&repo, &refs).map_err(explain_remote_failure)?;
        let went_to = repository
            .map(str::to_string)
            .or_else(|| default_push_remote(&repo));
        // A push whose destination is not known sends no notes.
        if let Some(went_to) = went_to {
            sync_notes_alongside(
                &repo,
                Some(&went_to),
                sync_provenance_notes_push_locked,
                &mut output,
            );
        }
        Ok(output)
    }

    /// Pushes exactly one tag ref. Using a fully-qualified refspec avoids an
    /// ambiguous branch/tag name from publishing the wrong object.
    pub fn push_tag(repo_path: &str, remote: &str, tag: &str) -> Result<String, CommandError> {
        Self::push_tag_with_policy(repo_path, remote, tag, SecretPolicy::Enforce)
    }

    /// [`Self::push_tag`], with the secret scan of the commits the tag would
    /// send, as [`Self::push_planned_with_policy`] runs it.
    pub fn push_tag_with_policy(
        repo_path: &str,
        remote: &str,
        tag: &str,
        secrets: SecretPolicy,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _skip = crate::hooks::git_hooks::skip_for_override(&secrets);
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        crate::engine::remotes::require_configured(&repo, remote)?;
        let argv = Self::push_tag_argv(remote, tag)?;
        guard_pushed_secrets(&repo, Some(remote), PushRefs::Tag(tag), secrets)?;
        git_text_network(&repo, &Self::argv_refs(&argv)[1..]).map_err(explain_remote_failure)
    }

    /// Deletes exactly one tag on a configured remote. The local tag stays.
    pub fn delete_remote_tag(
        repo_path: &str,
        remote: &str,
        tag: &str,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        crate::engine::remotes::require_configured(&repo, remote)?;
        let argv = Self::delete_remote_tag_argv(remote, tag)?;
        git_text_network(&repo, &Self::argv_refs(&argv)[1..]).map_err(explain_remote_failure)
    }

    /// Git's arguments (no program) for the merge step of `mode`. Shared by
    /// the command gate and [`Self::merge_branch`], so the judged line is the
    /// line that runs. A squash is `merge --squash`, followed by the commit
    /// [`Self::squash_commit_argv`] describes when anything was staged.
    pub fn merge_argv(branch: &str, mode: MergeMode) -> Vec<&str> {
        match mode {
            MergeMode::Default => vec!["merge", "--no-edit", branch],
            MergeMode::FfOnly => vec!["merge", "--ff-only", "--no-edit", branch],
            MergeMode::NoFf => vec!["merge", "--no-ff", "--no-edit", branch],
            MergeMode::Squash => vec!["merge", "--squash", branch],
        }
    }

    /// The commit that records a squash of `branch`, message included.
    pub fn squash_commit_argv(branch: &str) -> [String; 3] {
        [
            "commit".into(),
            "-m".into(),
            format!("Merge branch '{branch}' (squashed)"),
        ]
    }

    /// Merges `branch_name` into the checked-out branch. `gate` is asked
    /// about each git command, as git's arguments, before it runs; a squash
    /// asks twice, for the merge and then for its commit.
    pub fn merge_branch(
        repo_path: &str,
        branch_name: &str,
        mode: MergeMode,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_short_ref_name(branch_name)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        if mode == MergeMode::Squash {
            return Self::squash_merge_locked(&repo, Some(repo_path), branch_name, gate)
                .map(|committed| {
                    if committed {
                        return format!("Squashed {branch_name} into one commit");
                    }
                    // Git keeps an autostash for a commit that will not come.
                    let nothing = format!("Nothing to squash: {branch_name} is already merged");
                    match crate::engine::stash::autostash_note(&repo) {
                        Some(note) => format!("{note}\n\n{nothing}"),
                        None => nothing,
                    }
                })
                .map_err(SquashFailure::into_error)
                .map_err(|e| crate::engine::stash::keep_autostash(&repo, e));
        }
        // Only a fast-forward-only merge is guaranteed to write no commit.
        if mode != MergeMode::FfOnly {
            Self::refuse_fixture_identity(&repo, false)?;
        }
        Self::refuse_autostash_loss(&repo, Autostash::Merge, "Nothing was merged")?;
        let argv = Self::merge_argv(branch_name, mode);
        gate(&GateArgv::plain_args(&argv))?;
        let op_snapshot = Self::record_op_snapshot_under_repo_lock(
            &repo,
            repo_path,
            &format!("git merge {branch_name}"),
        )?;
        let merged = git_text(&repo, &argv).map_err(|e| {
            if !matches!(
                crate::engine::repo_op::detect_kind(&repo),
                Ok(Some(OperationKind::Merge))
            ) {
                Self::cleanup_unused_op_snapshot(&repo, &op_snapshot);
            }
            crate::engine::stash::keep_autostash(&repo, e)
        })?;
        Self::finish_op_snapshot(&repo, &op_snapshot);
        Ok(merged)
    }

    /// Squash-merges `branch` into the checkout at `repo` and commits it.
    /// `Ok(false)` when the merge staged nothing: the branch's changes are
    /// already there, which is not a failure. Caller MUST hold the repository
    /// mutation lock. The one squash path: worktree teardown uses it too.
    /// `snapshot_repo_path` records an undo snapshot first; teardown passes `None`.
    pub(crate) fn squash_merge_locked(
        repo: &Path,
        snapshot_repo_path: Option<&str>,
        branch: &str,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<bool, SquashFailure> {
        // Checked first: once the merge has staged the squash, a missing
        // identity would leave it stranded in the index.
        Self::require_commit_identity(repo).map_err(SquashFailure::Merge)?;
        Self::refuse_autostash_loss(repo, Autostash::Merge, "Nothing was merged")
            .map_err(SquashFailure::Merge)?;
        let merge = Self::merge_argv(branch, MergeMode::Squash);
        gate(&GateArgv::plain_args(&merge)).map_err(SquashFailure::Merge)?;
        let op_snapshot = if let Some(repo_path) = snapshot_repo_path {
            Some(
                Self::record_op_snapshot_under_repo_lock(
                    repo,
                    repo_path,
                    &format!("git merge --squash {branch}"),
                )
                .map_err(SquashFailure::Merge)?,
            )
        } else {
            None
        };
        if let Err(err) = git_text(repo, &merge) {
            if let Some(ref snap) = op_snapshot {
                if !matches!(
                    crate::engine::repo_op::detect_kind(repo),
                    Ok(Some(OperationKind::Merge))
                ) {
                    Self::cleanup_unused_op_snapshot(repo, snap);
                }
            }
            return Err(SquashFailure::Conflict(err));
        }
        let staged_note = |e: CommandError| {
            SquashFailure::Commit(e.wrap(|e| {
                format!(
                    "The squashed changes of {branch} are staged but could not be committed: {e}. \
                     Commit the staged changes, or undo them with `git reset --merge`."
                )
            }))
        };
        // `git merge` refuses to start over staged changes, so whatever is
        // staged now is the squash.
        let staged = git_text(repo, &["diff", "--cached", "--name-only"]).map_err(staged_note)?;
        if staged.trim().is_empty() {
            // Nothing to commit, so nothing is parked: `merge --squash` left
            // its message file behind, and with it a repository that reads as
            // mid-squash for good. It is this call's, so it goes.
            let message = crate::engine::git_cli::resolve_git_dir(repo)
                .map_err(SquashFailure::Commit)?
                .join("SQUASH_MSG");
            match std::fs::remove_file(&message) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(SquashFailure::Commit(
                        format!(
                        "The squash of {branch} staged nothing, but {} could not be removed: {e}",
                        message.display()
                    )
                        .into(),
                    ))
                }
            }
            return Ok(false);
        }
        let commit = Self::squash_commit_argv(branch);
        let commit: Vec<&str> = commit.iter().map(String::as_str).collect();
        let unfinished = |e| Self::unfinished_squash_commit(repo, branch, e);
        gate(&GateArgv::plain_args(&commit)).map_err(unfinished)?;
        git_text(repo, &commit).map_err(unfinished)?;
        if let Some(snapshot) = &op_snapshot {
            Self::finish_op_snapshot(repo, snapshot);
        }
        Ok(true)
    }

    /// The failure of a squash's commit step. Stopped in `post-commit`, the
    /// commit is made and nothing is left staged.
    pub(crate) fn unfinished_squash_commit(
        repo: &Path,
        branch: &str,
        error: CommandError,
    ) -> SquashFailure {
        let staged = git_text(
            repo,
            &[
                "diff",
                "--cached",
                "--name-only",
                "--ignore-submodules=none",
            ],
        );
        SquashFailure::Commit(error.wrap(|e| match staged.as_deref().map(str::trim) {
            Ok("") => format!(
                "The squashed changes of {branch} are committed, but Git did not finish: {e}"
            ),
            _ => format!(
                "The squashed changes of {branch} are staged but could not be committed: {e}. \
                 Commit the staged changes, or undo them with `git reset --merge`."
            ),
        }))
    }

    /// Resolves the upstream for a restack of `branch` onto `onto`: where
    /// `branch` forked, NOT the new base itself. After the parent branch was
    /// rewritten, `onto..branch` still contains the stale pre-image commits
    /// and replaying them conflicts. --fork-point recovers the pre-rewrite
    /// fork from the reflog; plain merge-base covers reflog-less clones;
    /// unrelated histories fall back to `onto`.
    ///
    /// Caller MUST hold the repo mutation lock: the value returned here is
    /// frozen into the argv the harness gate judges AND the argv executed,
    /// closing the plan-vs-execute TOCTOU.
    ///
    /// `requested` is the caller's own record of where `branch` was cut — the
    /// tip its parent carried when the stack was last read. Cascading a stack
    /// needs it: the moment the parent has been rebased, `merge-base(parent,
    /// branch)` collapses back to the trunk, and replaying from there would
    /// re-apply the parent's own commits on top of the parent. A requested
    /// fork point that is not an ancestor of `branch` is refused rather than
    /// quietly swapped for the computed one — the caller planned one specific
    /// rewrite, and silently widening it is how a cascade becomes an accident.
    pub fn prepare_restack(
        repo_canon: &Path,
        branch: &str,
        onto: &str,
        requested: Option<&str>,
    ) -> Result<String, CommandError> {
        validate_short_ref_name(branch)?;
        validate_short_ref_name(onto)?;
        if let Some(fork_point) = requested {
            validate_oid(fork_point)?;
            // `git_captured`, not `git_text`: a non-zero exit means "not an
            // ancestor", while a spawn failure means the question was never
            // asked. Flattening both into one Err would let a git that could
            // not run read exactly like a fork point that was checked and
            // rejected — and the caller would retry into the same wall.
            let run = git_captured(
                repo_canon,
                &["merge-base", "--is-ancestor", fork_point, branch],
            )?;
            if !run.success {
                return Err(format!(
                    "Fork point {} is not an ancestor of '{branch}', so the stack this \
                     restack was planned from is no longer the stack on disk. Reload and retry.",
                    &fork_point[..fork_point.len().min(12)]
                )
                .into());
            }
            return Ok(fork_point.to_string());
        }
        if let Ok(all_meta) = Self::read_stack_metadata(repo_canon) {
            if let Some(meta) = all_meta.get(branch) {
                if meta.parent_branch == onto {
                    if let Some(ref base_oid) = meta.base_oid {
                        if validate_oid(base_oid).is_ok()
                            && git_captured(
                                repo_canon,
                                &["merge-base", "--is-ancestor", base_oid, branch],
                            )
                            .is_ok_and(|run| run.success)
                        {
                            return Ok(base_oid.clone());
                        }
                    }
                }
            }
        }
        Ok([
            vec!["merge-base", "--fork-point", onto, branch],
            vec!["merge-base", onto, branch],
        ]
        .into_iter()
        .find_map(|argv| {
            git_text(repo_canon, &argv)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| onto.to_string()))
    }

    /// Prepares moving every branch in `updates` from its old to its new commit,
    /// and each checkout that has one along with it. Changes nothing yet.
    ///
    /// The inner `Err` says why it must not be done: a checkout is missing, its
    /// index is locked, it is busy, or it holds changes the move would run over.
    /// `git worktree lock` is no reason: it only keeps a worktree from being removed.
    /// Without `are_there` the branches are not at their old commits yet, and the
    /// checkouts are not looked at.
    fn plan_branch_moves(
        repo_canon: &Path,
        updates: &[ReplayRefUpdate],
        are_there: bool,
    ) -> Result<Result<BranchMoves, String>, CommandError> {
        let names = updates.iter().map(|update| update.short_name.as_str());
        let holders = match restack_holders(repo_canon, names)? {
            Ok(holders) => holders,
            Err(reason) => return Ok(Err(reason)),
        };
        let mut plans: Vec<BranchMovePlan> = Vec::with_capacity(updates.len());
        for (update, holders) in updates.iter().zip(holders) {
            let old_tree = restack_tree_of(repo_canon, &update.old_oid)?;
            let new_tree = restack_tree_of(repo_canon, &update.new_oid)?;
            if are_there {
                if let Err(reason) = refuse_unsafe_restack_holders(
                    repo_canon,
                    &update.short_name,
                    &old_tree,
                    &new_tree,
                    &holders,
                ) {
                    return Ok(Err(reason));
                }
            }
            let mut pre_digests = Vec::with_capacity(holders.len());
            for holder in &holders {
                let digest = restack_cached_index_digest(&holder.path, &old_tree)?;
                pre_digests.push(digest);
            }
            let switch = |from: &str, to: &str| {
                HostCommand::git(["read-tree", "-m", "-u"])
                    .oid(from)
                    .oid(to)
            };
            plans.push(BranchMovePlan {
                update: update.clone(),
                advance: switch(&old_tree, &new_tree),
                put_back: switch(&new_tree, &old_tree),
                old_tree,
                new_tree,
                holders,
                pre_digests,
            });
        }
        Ok(Ok(BranchMoves {
            update_refs: HostCommand::git(["update-ref", "--stdin"]),
            refresh_index: HostCommand::git(["update-index", "-q", "--refresh"]),
            plans,
            refs_only: false,
        }))
    }

    /// `git replay` for one branch. Without `--contained`, so a branch that
    /// points into the same commits is not moved along.
    pub(crate) fn replay_branch_argv(onto_oid: &str, base_oid: &str, branch: &str) -> HostCommand {
        HostCommand::git(["replay", "--ref-action=print", "--onto"])
            .oid(onto_oid)
            .range(base_oid, &format!("refs/heads/{branch}"))
    }

    /// Refuses when the installed Git cannot run [`Self::replay_branch_argv`].
    ///
    /// Asked beforehand, because a missing command exits with 1, which is also
    /// how `git replay` reports a conflict.
    pub(crate) fn require_replay(repo_canon: &Path) -> Result<(), CommandError> {
        let help = git_captured(repo_canon, &["replay", "-h"])?;
        let offered = [&help.stdout, &help.stderr]
            .iter()
            .any(|text| String::from_utf8_lossy(text).contains("--ref-action"));
        if offered {
            return Ok(());
        }
        let version = git_text(repo_canon, &["version"])?;
        Err(format!(
            "it needs `git replay --ref-action`, which came with Git 2.53, and Waylode uses {} \
             from {}. Install a newer Git.{}`git rebase --onto` does without it",
            version.trim(),
            crate::engine::git_cli::git_program(repo_canon),
            crate::engine::restack_facts::BY_HAND,
        )
        .into())
    }

    /// Runs `replay`, an allowed [`Self::replay_branch_argv`] for `branch` from
    /// `base_oid`, and answers with the commit `branch` would point at. Writes
    /// objects only: no ref, index or file changes.
    pub(crate) fn replay_branch(
        repo_canon: &Path,
        replay: Allowed<'_>,
        base_oid: &str,
        branch: &str,
        old_tip: &str,
    ) -> Result<BranchReplay, CommandError> {
        let copied_nothing =
            || CommandError::from(format!("git replay found no commits of '{branch}' to copy"));
        Self::refuse_fixture_identity(repo_canon, false)?;
        let run = replay.run(git_captured)?.require_complete("git replay")?;
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        match run.status_code {
            0 => {}
            1 => {
                // Git 2.53 also exits with 1 when the range is empty, and says
                // nothing about it; later versions exit with 0 then.
                let range = format!("{base_oid}..{old_tip}");
                let own = git_text(repo_canon, &["rev-list", "--max-count=1", &range, "--"])?;
                if own.trim().is_empty() {
                    return Err(copied_nothing());
                }
                return Ok(BranchReplay::Conflict);
            }
            code => {
                return Err(match stderr.is_empty() {
                    true => format!("git replay exited {code}"),
                    false => summarize_git_failure(&stderr),
                }
                .into())
            }
        }
        match parse_replay_updates(&run.stdout)?.as_slice() {
            [only] if only.short_name == branch && only.old_oid == old_tip => {
                Ok(BranchReplay::NewTip(only.new_oid.clone()))
            }
            // It copied nothing. That is never a branch that has been restacked.
            [] => Err(copied_nothing()),
            _ => Err(format!("git replay did not answer for '{branch}' at {old_tip} alone").into()),
        }
    }

    /// What a restack from `old_tip` to `new_tip` that was stopped has written into
    /// `checkout`. Somebody can have changed the same files since, so it does not say
    /// that they can go.
    pub(crate) fn files_a_restack_left(
        repo: &Path,
        old_tip: &str,
        new_tip: &str,
        checkout: &Path,
    ) -> Option<String> {
        let at = checkout.display();
        let trees = restack_tree_of(repo, old_tip)
            .and_then(|old| restack_tree_of(repo, new_tip).map(|new| (old, new)))
            .map_err(CommandError::into_message);
        match trees.and_then(|(old, new)| changed_among_incoming(repo, &old, &new, checkout)) {
            Ok(None) => None,
            Ok(Some(named)) => Some(format!(
                "These files in {at} can still be from the restack; look at them before you \
                 commit: {named}"
            )),
            Err(why) => Some(format!(
                "Whether files of the restack are left in {at} could not be checked: {why}"
            )),
        }
    }

    /// Moves `branch` alone from `from` to `to`, after its ref moved and its checkout
    /// did not follow. The checkout already shows `to`, so nothing in it changes.
    pub(crate) fn plan_ref_put_back(branch: &str, from: &str, to: &str) -> BranchMoves {
        let switch = || HostCommand::git(["read-tree", "-m", "-u"]);
        BranchMoves {
            update_refs: HostCommand::git(["update-ref", "--stdin"]),
            refresh_index: HostCommand::git(["update-index", "-q", "--refresh"]),
            plans: vec![BranchMovePlan {
                update: ReplayRefUpdate {
                    refname: format!("refs/heads/{branch}"),
                    short_name: branch.to_string(),
                    new_oid: to.to_string(),
                    old_oid: from.to_string(),
                },
                old_tree: String::new(),
                new_tree: String::new(),
                holders: Vec::new(),
                pre_digests: Vec::new(),
                advance: switch(),
                put_back: switch(),
            }],
            refs_only: true,
        }
    }

    /// [`Self::plan_branch_moves`] for `(branch, old tip, new tip)`.
    pub(crate) fn plan_moves(
        repo_canon: &Path,
        moves: &[(&str, &str, &str)],
    ) -> Result<Result<BranchMoves, String>, CommandError> {
        let mut updates = Vec::with_capacity(moves.len());
        for (branch, old_tip, new_tip) in moves {
            validate_short_ref_name(branch)?;
            updates.push(ReplayRefUpdate {
                refname: format!("refs/heads/{branch}"),
                short_name: branch.to_string(),
                new_oid: new_tip.to_string(),
                old_oid: old_tip.to_string(),
            });
        }
        Self::plan_branch_moves(repo_canon, &updates, true)
    }

    /// [`Self::plan_moves`] for a branch that will only be at `from` when this runs, so
    /// that its commands can be asked about before. Whether the checkout can follow is
    /// seen by [`AllowedMoves::run`] alone: until then git compares it with another commit.
    pub(crate) fn plan_move_from_elsewhere(
        repo_canon: &Path,
        branch: &str,
        from: &str,
        to: &str,
    ) -> Result<Result<BranchMoves, String>, CommandError> {
        validate_short_ref_name(branch)?;
        let update = ReplayRefUpdate {
            refname: format!("refs/heads/{branch}"),
            short_name: branch.to_string(),
            new_oid: to.to_string(),
            old_oid: from.to_string(),
        };
        Self::plan_branch_moves(repo_canon, &[update], false)
    }

    /// The merge commits among the commits of `tip` since `base`, newest first.
    pub(crate) fn merge_commits_since(
        repo_canon: &Path,
        base: &str,
        tip: &str,
    ) -> Result<Vec<String>, CommandError> {
        let range = format!("{base}..{tip}");
        let listed = git_text(repo_canon, &["rev-list", "--merges", &range, "--"])?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    pub fn create_tag(
        repo_path: &str,
        tag_name: &str,
        commit_id: Option<&str>,
        message: Option<&str>,
        sign: bool,
        signing_key: Option<&str>,
    ) -> Result<(), CommandError> {
        Self::create_tag_with_policy(
            repo_path,
            tag_name,
            commit_id,
            message,
            sign,
            signing_key,
            SecretPolicy::Enforce,
        )
    }

    /// [`Self::create_tag`] with the policy of the secret scan of its message
    /// named: a tag's message is pushed with the tag.
    pub fn create_tag_with_policy(
        repo_path: &str,
        tag_name: &str,
        commit_id: Option<&str>,
        message: Option<&str>,
        sign: bool,
        signing_key: Option<&str>,
        secrets: SecretPolicy,
    ) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::create_tag_argv(tag_name, commit_id, message, sign, signing_key)?;
        if let Some(message) = message {
            guard_tag_message(tag_name, message, secrets)?;
        }
        // An annotated or signed tag records the configured identity as its tagger.
        if message.is_some() || sign || signing_key.is_some() {
            Self::refuse_fixture_identity(&repo, false)?;
        }
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Ok(())
    }

    pub fn delete_tag(repo_path: &str, tag_name: &str) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        let argv = Self::delete_tag_argv(tag_name)?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Ok(())
    }

    /// Discards working-tree changes at `file_path`: `git restore` reverts
    /// tracked modifications, `git clean` removes untracked entries.
    ///
    /// Neither failure may read as success. A failed restore is an error —
    /// except when the path was an untracked file that `clean` then removed
    /// (restore cannot match untracked paths, so that pair of outcomes means
    /// the discard completed). A clean failure after a successful restore is
    /// also an error: the tree is half-discarded, and the caller must know.
    pub fn discard_changes(repo_path: &str, file_path: &str) -> Result<(), CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        let dest = sandbox_join(&repo, file_path)?;
        // A file and a folder that changed places are refused here too.
        crate::engine::stash::changed_places(&repo, &[file_path.to_string()])
            .map_err(|e| e.wrap(|why| format!("Nothing was discarded: {why}")))?;
        // Existence before the fact is what separates "untracked file that
        // clean will remove" from a pathspec that never matched anything.
        let existed_before = std::fs::symlink_metadata(&dest).is_ok();
        // Same :(literal) convention as stage/unstage: glob metacharacters in
        // a user path (notably "*") must match exactly themselves, never
        // expand across the working tree.
        let spec = format!(":(literal){file_path}");
        let restore_result = git_text(&repo, &["restore", "--", &spec]);
        let clean_result = git_text(&repo, &["clean", "-f", "--", &spec]);
        match (restore_result, clean_result) {
            (Ok(_), Ok(_)) => Ok(()),
            (Ok(_), Err(e)) => Err(e.wrap(|e| {
                format!(
                    "restored '{}' but cleaning untracked files failed: {}",
                    file_path, e
                )
            })),
            (Err(_restore_err), Ok(_)) if existed_before && !dest.exists() => {
                // Purely untracked path: restore could not match it (expected),
                // and clean removed it, so the requested end state was reached.
                Ok(())
            }
            (Err(restore_err), _) => Err(restore_err),
        }
    }

    /// Builds the exact `git restore` argv for restoring `file_path` from
    /// `commit_id` (or its first parent `<commit_id>^` when `parent` is true).
    ///
    /// Shared by `cmd_restore_file_from_commit` (for command-gate judging) and
    /// [`Self::restore_file_from_commit`] (for execution) so the judged line
    /// and the spawned line cannot drift.
    pub fn restore_file_from_commit_argv(
        commit_id: &str,
        file_path: &str,
        parent: bool,
    ) -> Result<HostCommand, CommandError> {
        validate_oid(commit_id)?;
        if file_path.is_empty() || file_path.contains('\0') {
            return Err("Invalid file path".into());
        }
        let restore = HostCommand::git(["restore", "--source"]);
        let restore = if parent {
            restore.first_parent_of(commit_id)
        } else {
            restore.oid(commit_id)
        };
        Ok(restore.word("--").literal_path(file_path))
    }

    /// Restores a single file's working-tree content from `commit_id` (or from
    /// `<commit_id>^` when `parent` is true, allowing recovery of files deleted
    /// in `commit_id`).
    ///
    /// Git overwrites without asking, so the path is checked here, inside the
    /// locks. `Some` means nothing was restored: a person has to see what would
    /// be lost and pass its token as `confirmed`.
    ///
    /// Leaves the index untouched unless the user stages the restored file.
    /// Acquires `worktree_mutation_lock` before `repo_mutation_lock` to respect
    /// the canonical [`LockTier`] order.
    pub fn restore_file_from_commit(
        repo_path: &str,
        commit_id: &str,
        file_path: &str,
        parent: bool,
        confirmed: Option<&str>,
    ) -> Result<Option<crate::engine::restore_loss::RestoreLoss>, CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid(commit_id)?;
        let _dest = sandbox_join(&repo, file_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _wt_guard = _wt_lock.lock()?;
        let _repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = _repo_lock.lock()?;
        if parent {
            let parent_ref = format!("{commit_id}^");
            if git_text(&repo, &["rev-parse", "--verify", "--quiet", &parent_ref]).is_err() {
                let commit_ref = format!("{commit_id}^{{commit}}");
                if git_text(&repo, &["rev-parse", "--verify", "--quiet", &commit_ref]).is_ok() {
                    return Err(format!(
                        "Commit '{commit_id}' is a root commit and has no parent version to restore"
                    )
                    .into());
                }
                return Err(format!("Cannot resolve parent of commit '{commit_id}'").into());
            }
        }
        let argv = Self::restore_file_from_commit_argv(commit_id, file_path, parent)?;
        crate::engine::restore_loss::require_source(&repo, commit_id, parent, file_path)?;
        let loss = crate::engine::restore_loss::check(&repo, file_path)?;
        if let Some(loss) = loss.filter(|loss| confirmed != Some(loss.token.as_str())) {
            return Ok(Some(loss));
        }
        git_text(&repo, &Self::argv_refs(&argv)[1..])?;
        Ok(None)
    }

    pub fn stash_save(repo_path: &str, message: Option<&str>) -> Result<String, CommandError> {
        Self::stash_save_with(repo_path, message, StashSaveOptions::default())
    }

    pub fn stash_save_with(
        repo_path: &str,
        message: Option<&str>,
        options: StashSaveOptions,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        options.validate_staged()?;
        options.validate_paths(&repo)?;
        options.refuse_half_way_selections(&repo)?;
        Self::refuse_if_parked(&repo, "stash")?;
        let argv = options.argv(message);
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        let pushed = if options.staged_only {
            crate::engine::stash::push_staged(&repo, &args, staged_message(message))
        } else {
            crate::engine::stash::push(&repo, &args, &options.paths, message).and_then(
                |(printed, made)| {
                    // Git calls this a success. Its words alone could be the
                    // person's own message, on an entry that was made.
                    let nothing = printed.trim() == "No local changes to save";
                    if made == Made::Nothing && nothing {
                        return Err(PushError::Refused(
                            "Git found no local changes to save.".into(),
                        ));
                    }
                    Ok(printed)
                },
            )
        };
        match pushed {
            Ok(printed) => Ok(printed),
            Err(PushError::Refused(error)) => {
                Err(error.wrap(|why| format!("Nothing was stashed. {why}")))
            }
            Err(PushError::NothingSaved(error) | PushError::Saved(error)) => Err(error),
        }
    }

    /// Refuses when the worktree is already parked mid-operation, naming it.
    ///
    /// Starting a cherry-pick on top of a parked rebase does not queue behind
    /// it — git refuses with a message about internals, or worse, the second
    /// operation's control files collide with the first's. Consulting the same
    /// detector the recovery banner uses means the refusal names the operation
    /// the user can actually see and abort.
    pub(crate) fn refuse_if_parked(repo_canon: &Path, verb: &str) -> Result<(), CommandError> {
        if let Some(parked) = crate::engine::repo_op::detect(repo_canon)? {
            return Err(format!(
                "Cannot {verb} while a {} is in progress. Finish or abort it first.",
                parked.kind.label()
            )
            .into());
        }
        Ok(())
    }

    /// Renders the argv for a cherry-pick or revert of `commits`.
    ///
    /// Shared by the write gate and the executor so the judged line is the run
    /// line. `--` is not applicable (these take revisions, not paths), so the
    /// leading-dash rejection in `validate_oid_or_revision` is what keeps a
    /// commit-ish from turning into a flag.
    ///
    /// `mainline` is the 1-based parent git replays a merge commit against
    /// (`-m`). It names a parent of one commit, so it goes with one commit.
    pub fn replay_argv(
        subcommand: &str,
        commits: &[String],
        no_commit: bool,
        record_origin: bool,
        mainline: Option<u32>,
    ) -> Result<Vec<String>, CommandError> {
        let mut argv = vec!["git".to_string(), subcommand.to_string()];
        if no_commit {
            argv.push("--no-commit".into());
        } else {
            // Both verbs open an editor for the message by default. The editor
            // is pinned to `true` process-wide, but saying `--no-edit` here
            // makes the intent explicit in the line the gate judges.
            argv.push("--no-edit".into());
            // `-x` appends `(cherry picked from commit <sha>)` to the commit
            // message; only valid when cherry-picking and recording a commit.
            if subcommand == "cherry-pick" && record_origin {
                argv.push("-x".into());
            }
        }
        if let Some(parent) = mainline {
            if parent == 0 {
                return Err("Parents of a merge commit are numbered from 1".into());
            }
            if commits.len() != 1 {
                return Err("Choose a parent for one merge commit at a time".into());
            }
            argv.push("-m".into());
            argv.push(parent.to_string());
        }
        argv.extend(commits.iter().cloned());
        Ok(argv)
    }

    /// Validates the commit list shared by cherry-pick and revert.
    ///
    /// An empty list would make git operate on `HEAD` implicitly for some
    /// verbs, which is never what a UI meant to send.
    fn validate_replay_commits(commits: &[String]) -> Result<(), CommandError> {
        if commits.is_empty() {
            return Err("No commits were selected".into());
        }
        if commits.len() > MAX_REPLAY_COMMITS {
            return Err(format!(
                "Too many commits selected ({}); the limit is {MAX_REPLAY_COMMITS}",
                commits.len()
            )
            .into());
        }
        for commit in commits {
            validate_oid_or_revision(commit)?;
        }
        Ok(())
    }

    /// Refuses a `mainline` that `commit` does not have, before anything runs.
    fn validate_mainline(repo: &Path, commit: &str, mainline: u32) -> Result<(), CommandError> {
        let line = git_text(repo, &["rev-list", "--parents", "-n", "1", commit, "--"])?;
        let parents = line.split_whitespace().count().saturating_sub(1);
        if parents < 2 {
            return Err(
                format!("{commit} is not a merge commit, so it has no parent to choose").into(),
            );
        }
        if mainline as usize > parents {
            return Err(format!(
                "{commit} has {parents} parents, so there is no parent {mainline}"
            )
            .into());
        }
        Ok(())
    }

    /// Replays `commits` onto the current branch.
    ///
    /// A merge commit is replayed against its parent number `mainline`; git
    /// refuses one without it.
    ///
    /// When `record_origin` is true, passes `-x` so git appends
    /// `(cherry picked from commit <sha>)` to each resulting commit message.
    /// Combining `record_origin` with `no_commit` is rejected rather than
    /// silently dropping provenance.
    ///
    /// A conflict leaves the repository parked mid-cherry-pick, which is a
    /// legitimate outcome rather than a corruption: `repo_op` detects it and
    /// the banner offers continue/skip/abort. The error therefore reports the
    /// conflict without attempting a rollback that would discard the user's
    /// chance to resolve it.
    pub fn cherry_pick(
        repo_path: &str,
        commits: &[String],
        no_commit: bool,
        record_origin: bool,
        mainline: Option<u32>,
    ) -> Result<String, CommandError> {
        if record_origin && no_commit {
            return Err("Cannot record cherry-pick origin (-x) together with --no-commit".into());
        }
        Self::replay(
            repo_path,
            "cherry-pick",
            commits,
            no_commit,
            record_origin,
            mainline,
        )
    }

    /// Records the inverse of `commits` as new commits. Same parked-on-conflict
    /// and `mainline` semantics as [`cherry_pick`].
    pub fn revert(
        repo_path: &str,
        commits: &[String],
        no_commit: bool,
        mainline: Option<u32>,
    ) -> Result<String, CommandError> {
        Self::replay(repo_path, "revert", commits, no_commit, false, mainline)
    }

    fn replay(
        repo_path: &str,
        subcommand: &str,
        commits: &[String],
        no_commit: bool,
        record_origin: bool,
        mainline: Option<u32>,
    ) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        Self::validate_replay_commits(commits)?;
        let argv = Self::replay_argv(subcommand, commits, no_commit, record_origin, mainline)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        Self::refuse_if_parked(&repo, subcommand)?;
        // A replayed commit keeps its author but records the configured
        // committer; `--no-commit` records nothing.
        if !no_commit {
            Self::refuse_fixture_identity(&repo, false)?;
        }
        if let (Some(parent), [commit]) = (mainline, commits) {
            Self::validate_mainline(&repo, commit, parent)?;
        }
        let op_snapshot = if subcommand == "cherry-pick" {
            let summary_target = if commits.len() == 1 {
                commits[0].clone()
            } else {
                format!("{} commits", commits.len())
            };
            Some(Self::record_op_snapshot(
                repo_path,
                &format!("git cherry-pick {summary_target}"),
                None,
                None,
                &OpAsk::default(),
            )?)
        } else {
            None
        };
        match git_text(&repo, &Self::argv_refs(&argv)[1..]) {
            Ok(out) => {
                if let Some(snapshot) = &op_snapshot {
                    Self::finish_op_snapshot(&repo, snapshot);
                }
                Ok(out)
            }
            Err(err) => {
                if let Some(ref snap) = op_snapshot {
                    if crate::engine::repo_op::detect_kind(&repo)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        Self::cleanup_unused_op_snapshot(&repo, snap);
                    }
                }
                Err(err)
            }
        }
    }

    /// The line that starts a bisect, with the program name first. Shared by
    /// the gate and [`Self::bisect_start`]. The closing `--` keeps git from
    /// taking a revision it does not know for a path.
    pub fn bisect_start_argv(bad: &str, good: &str) -> Result<Vec<String>, CommandError> {
        validate_oid_or_revision(bad)?;
        validate_oid_or_revision(good)?;
        Ok(["git", "bisect", "start", bad, good, "--"]
            .map(str::to_string)
            .to_vec())
    }

    /// Starts a bisect between a commit that has the problem and an older one
    /// that does not, and checks out the first commit to test.
    ///
    /// It leaves the repository parked, which is the point: `repo_op` detects
    /// it and the banner offers good, bad, skip and end. Git undoes its own
    /// start when it refuses the pair or cannot check a commit out.
    pub fn bisect_start(repo_path: &str, bad: &str, good: &str) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        let argv = Self::bisect_start_argv(bad, good)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        Self::refuse_if_parked(&repo, "start a bisect")?;
        git_text(&repo, &Self::argv_refs(&argv)[1..])
    }

    /// Renders the argv for a reset. Shared by the gate and the executor.
    pub fn reset_argv(mode: ResetMode, target: &str) -> Vec<&str> {
        vec!["git", "reset", mode.flag(), target]
    }

    /// Moves the current branch to `target`, discarding as much as `mode` says.
    ///
    /// `--hard` destroys uncommitted work irrecoverably, which is why the mode
    /// is an enum rather than a passthrough string: no caller can invent a
    /// fifth mode, and the write gate sees a rendered line it can rank by
    /// destructiveness.
    pub fn reset(repo_path: &str, mode: ResetMode, target: &str) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        validate_oid_or_revision(target)?;
        let _wt_lock = worktree_mutation_lock(&repo);
        let _guard = _wt_lock.lock()?;
        // A reset mid-merge silently abandons the merge's state instead of
        // ending it; the user wants abort, and the banner offers it.
        Self::refuse_if_parked(&repo, "reset")?;
        let argv = Self::reset_argv(mode, target);
        let op_snapshot = Self::record_op_snapshot(
            repo_path,
            &format!("git reset {} {target}", mode.flag()),
            None,
            None,
            &OpAsk::default(),
        )?;
        match git_text(&repo, &argv[1..]) {
            Ok(out) => {
                Self::finish_op_snapshot(&repo, &op_snapshot);
                Ok(out)
            }
            Err(err) => {
                Self::cleanup_unused_op_snapshot(&repo, &op_snapshot);
                Err(err)
            }
        }
    }

    pub fn clone_repo(url: &str, target_dir: &str) -> Result<String, CommandError> {
        Self::clone_repo_with(url, target_dir, &CloneOptions::default(), &mut |_| {})
    }

    /// Clones with `options`, reporting each step of git's progress to
    /// `on_progress` as it happens.
    pub fn clone_repo_with(
        url: &str,
        target_dir: &str,
        options: &CloneOptions,
        on_progress: &mut dyn FnMut(&CloneProgress),
    ) -> Result<String, CommandError> {
        Self::clone_repo_cancellable(url, target_dir, options, None, on_progress)
    }

    /// Asks the clone registered under `progress_id` to stop. `false` when none
    /// is; the request is then kept for a few seconds, for a clone whose
    /// command has been sent but has not registered yet.
    pub fn cancel_clone(progress_id: &str) -> bool {
        if progress_id.is_empty() {
            return false;
        }
        let flags = clone_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(flag) = flags.get(progress_id) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            return true;
        }
        let mut intents = clone_cancel_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        intents.retain(|_, asked| asked.elapsed() <= CLONE_CANCEL_INTENT_LIFETIME);
        intents.insert(progress_id.to_string(), std::time::Instant::now());
        false
    }

    /// Asks every clone in this process to stop, for a quit: a clone that ends
    /// this way removes its own staging directory. Returns how many were asked.
    pub(crate) fn cancel_all_clones() -> usize {
        signal_clones(
            &clone_cancels()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// [`Self::clone_repo_with`], stoppable through [`Self::cancel_clone`] with
    /// the same `progress_id`. A cancelled clone publishes nothing and removes
    /// its staging directory.
    pub fn clone_repo_cancellable(
        url: &str,
        target_dir: &str,
        options: &CloneOptions,
        progress_id: Option<&str>,
        on_progress: &mut dyn FnMut(&CloneProgress),
    ) -> Result<String, CommandError> {
        let (_registration, cancel) = CloneCancelRegistration::register(progress_id);
        let cancelled = || cancel.load(std::sync::atomic::Ordering::SeqCst);
        if cancelled() {
            return Err(clone_cancelled());
        }
        validate_clone_url(url)?;
        options.validate()?;
        super::git_cli::require_git_for_clone(options.recurse_submodules)?;
        // Global Git runs from a neutral directory. Resolve local relative
        // sources first so that isolation does not reinterpret the user's URL.
        // Keep URL schemes and scp-like host:path syntax intact.
        let source_path = Path::new(url);
        let local_source = if source_path.is_relative()
            && (!url.contains(':')
                || matches!(
                    source_path.components().next(),
                    Some(
                        std::path::Component::CurDir
                            | std::path::Component::ParentDir
                            | std::path::Component::Prefix(_)
                    )
                )) {
            Some(
                super::process::canonicalize_plain(source_path)
                    .map_err(|error| format!("Cannot resolve local clone source: {error}"))?,
            )
        } else {
            None
        };
        let url = match &local_source {
            Some(source) => source.to_str().ok_or("Local clone source is not UTF-8")?,
            None => url,
        };
        let requested = Path::new(target_dir);
        let dest = resolve_clone_destination(requested)?;
        let is_parent_directory = dest.is_dir();
        if dest.join(".git").exists() {
            return Err("Destination is already a Git repository".into());
        }
        let clone_path = if is_parent_directory {
            resolve_clone_destination(&dest.join(crate::engine::git_cli::repo_name_from_url(url)))?
        } else {
            dest
        };
        if clone_path.join(".git").exists() {
            return Err(format!("Already cloned at {}", clone_path.display()).into());
        }
        let clone_str = clone_path.to_string_lossy().into_owned();
        let staging = allocate_clone_staging(
            clone_path
                .parent()
                .ok_or("Clone destination has no parent")?,
        )?;
        let staging_text = staging.to_string_lossy().into_owned();
        let mut argv = options.argv();
        argv.extend([url.to_string(), staging_text]);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let mut observer = CloneProgressObserver {
            pending: Vec::new(),
            last: None,
            sink: on_progress,
            cancel: Arc::clone(&cancel),
        };
        let result = git_global_observed_with_env(
            &args,
            NETWORK_TIMEOUT,
            &mut observer,
            &options.child_env(),
        )
        .and_then(|run| {
            // A cancel that came after git finished still wins here: nothing
            // is published until the rename below.
            if run.cancelled || cancelled() {
                Err(clone_cancelled())
            } else if run.success {
                Ok(())
            } else {
                Err(explain_remote_failure(clone_failure(&run).into()))
            }
        })
        .and_then(|_| {
            crate::fs_entry::rename_noreplace(&staging, &clone_path)
                .map_err(|error| {
                    format!(
                        "Cannot publish clone at {} without replacing an existing entry: {error}",
                        clone_path.display()
                    )
                })
                .map_err(CommandError::from)
        });
        if let Err(clone_err) = result {
            // This attempt exclusively created staging. Never remove `.git`
            // at the requested destination: another client may own it now.
            let removal = match std::fs::remove_dir_all(&staging) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
            // The flag, not the error, decides: a clone cancelled while it
            // waited for a process slot fails with the runner's own words.
            if cancelled() && removal.is_ok() {
                return Err(clone_cancelled());
            }
            return Err(partial_clone_message(clone_err.message(), &staging, removal).into());
        }
        Ok(clone_str)
    }

    /// Runs `git init` in an existing folder and returns its canonical path.
    ///
    /// Refuses a symlink, the filesystem root, a folder every account can write
    /// to (its `.git` could be replaced), and a folder that is or sits inside a
    /// repository: one nested in another hides its files from the outer one.
    pub fn init_repo(dir_path: &str) -> Result<String, CommandError> {
        if dir_path.is_empty() || dir_path.chars().any(char::is_control) {
            return Err("Invalid folder path".into());
        }
        let path = Path::new(dir_path);
        if !path.is_absolute() {
            return Err("Folder path must be absolute".into());
        }
        let meta = std::fs::symlink_metadata(path)
            .map_err(|error| format!("Cannot access folder '{}': {error}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Folder '{}' is a symlink; choose the folder it points to",
                path.display()
            )
            .into());
        }
        if !meta.is_dir() {
            return Err(format!("Not a directory: {}", path.display()).into());
        }
        let canonical = crate::engine::process::canonicalize_plain(path)
            .map_err(|error| format!("Cannot resolve folder '{}': {error}", path.display()))?;
        if canonical.parent().is_none() {
            return Err("The filesystem root cannot be made a Git repository".into());
        }
        if is_git_repository(&canonical) {
            return Err(format!("Already a Git repository: {}", canonical.display()).into());
        }
        if let Some(enclosing) = find_git_root(&canonical) {
            return Err(format!(
                "'{}' is inside the Git repository at {}",
                canonical.display(),
                enclosing.display()
            )
            .into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o002 != 0 {
                return Err(format!(
                    "Every account on this computer can write to '{}'; remove that permission \
                     before making it a Git repository",
                    canonical.display()
                )
                .into());
            }
        }
        let folder = canonical.to_str().ok_or("Folder path is not UTF-8")?;
        git_global(&["-C", folder, "init"])?;
        Ok(folder.to_string())
    }

    /// The folder the Clone dialog starts with: the parent of the last clone
    /// while it still exists, else `Projects` in the home folder when there is
    /// one, else the home folder.
    pub fn default_clone_dir(last_used: Option<&str>) -> Option<String> {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
            .map(PathBuf::from);
        default_clone_dir_in(last_used, home.as_deref())
    }

    /// Where [`Self::clone_repo_with`] would put a clone of `url`, and what
    /// would stop it, read from the filesystem alone. An empty `url` previews
    /// the destination folder itself.
    pub fn preview_clone_destination(
        url: &str,
        target_dir: &str,
    ) -> Result<CloneDestinationPreview, CommandError> {
        let url = url.trim();
        let dest = resolve_clone_destination(Path::new(target_dir.trim()))?;
        let is_parent_directory = dest.is_dir();
        let dest_is_repo = dest.join(".git").exists();
        let clone_path = if is_parent_directory && !url.is_empty() {
            resolve_clone_destination(&dest.join(crate::engine::git_cli::repo_name_from_url(url)))?
        } else {
            dest
        };
        let problem = if dest_is_repo {
            Some("Destination is already a Git repository".to_string())
        } else if is_parent_directory && url.is_empty() {
            None
        } else if clone_path.join(".git").exists() {
            Some(format!("Already cloned at {}", clone_path.display()))
        } else if std::fs::symlink_metadata(&clone_path).is_ok() {
            Some(format!("Already exists: {}", clone_path.display()))
        } else {
            None
        };
        Ok(CloneDestinationPreview {
            problem,
            trusted_folder: covering_trusted_folder(&clone_path),
            resolved_path: clone_path.to_string_lossy().into_owned(),
        })
    }
}

/// Where a clone would land. Mirrors `CloneDestinationPreview` in
/// `src/lib/repos/cloneDestination.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloneDestinationPreview {
    pub resolved_path: String,
    /// Why a clone there would fail, when it would.
    pub problem: Option<String>,
    /// The trusted folder the clone would sit in, which trusts it with no
    /// further question.
    pub trusted_folder: Option<String>,
}

fn default_clone_dir_in(last_used: Option<&str>, home: Option<&Path>) -> Option<String> {
    /// Resolved, because a clone refuses a destination that is itself a symlink
    /// (a linked `~/Projects`), and one that names no entry, such as `/`.
    fn usable(dir: &Path) -> Option<PathBuf> {
        if !dir.is_absolute() {
            return None;
        }
        crate::engine::process::canonicalize_plain(dir)
            .ok()
            .filter(|dir| dir.is_dir() && dir.file_name().is_some())
    }
    last_used
        .and_then(|dir| usable(Path::new(dir)))
        .or_else(|| {
            let home = home?;
            usable(&home.join("Projects")).or_else(|| usable(home))
        })
        .map(|dir| dir.to_string_lossy().into_owned())
}

/// The deepest live trusted folder `path` is in. A store that cannot be read
/// names none: the preview then promises nothing, and trust is judged again
/// when the clone is opened.
fn covering_trusted_folder(path: &Path) -> Option<String> {
    crate::repository_trust::folder::list_all()
        .ok()?
        .folders
        .into_iter()
        .filter(|entry| entry.live)
        // The store spells a folder `\\?\C:\...` on Windows and `path` is plain.
        .filter_map(|entry| crate::engine::process::canonicalize_plain(&entry.folder).ok())
        .filter(|folder| path.starts_with(folder))
        .max_by_key(|folder| folder.components().count())
        .map(|folder| folder.to_string_lossy().into_owned())
}

fn allocate_clone_staging(parent: &Path) -> Result<PathBuf, CommandError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("Cannot allocate clone staging directory: {error}"))?
        .as_nanos();
    for _ in 0..32 {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".gitpulse-clone-{}-{timestamp}-{next}",
            std::process::id()
        ));
        // `mode` is Unix-only; a `mut` builder is unused_mut on Windows
        // under clippy `-D warnings` (release/CI).
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(&path)
            }
            #[cfg(not(unix))]
            std::fs::DirBuilder::new().create(&path)
        };
        match created {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("Cannot create clone staging directory: {error}").into())
            }
        }
    }
    Err("Could not allocate a unique clone staging directory after 32 attempts".into())
}

/// Composes the user-facing error for a clone that failed and left a partial
/// private staging directory behind, reporting the cleanup that happened.
///
/// Cleanup failure preserves both the primary error and the retained path.
/// Taking the removal result makes that failure branch independently testable.
fn partial_clone_message(clone_err: &str, leftover: &Path, removal: std::io::Result<()>) -> String {
    match removal {
        Ok(()) => format!(
            "clone failed ({clone_err}); removed this attempt's staging directory at {}",
            leftover.display()
        ),
        Err(rm_err) => format!(
            "clone failed ({clone_err}); this attempt's staging directory at {} could not be removed \
             ({rm_err}); it is retained for manual recovery",
            leftover.display()
        ),
    }
}

/// Reads the linear commit range `onto..head` in oldest-first order, enforcing
/// the same ceiling ([`MAX_REPLAY_COMMITS`]) and merge-commit refusal for both
/// rebase planning ([`list_rebase_commits`]) and execution
/// ([`require_plan_covers_range`]) so the two cannot drift.
pub(crate) fn read_rebase_range(
    repo: &std::path::Path,
    onto: &str,
    head: &str,
) -> Result<Vec<RebaseRangeCommit>, CommandError> {
    let listing = git_text(
        repo,
        &[
            "log",
            "--reverse",
            &format!("--max-count={}", MAX_REPLAY_COMMITS + 1),
            "--format=%H%x00%P%x00%s",
            &format!("{onto}..{head}"),
        ],
    )?;
    let mut commits = Vec::new();
    for line in listing.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(3, '\0');
        let Some(oid) = fields.next() else { continue };
        let parents = fields.next().unwrap_or("");
        let summary = fields.next().unwrap_or("");
        if parents.split_whitespace().nth(1).is_some() {
            return Err(format!(
                "Rebase refused: {onto}..HEAD contains the merge commit {oid}, which a replay cannot carry"
            )
            .into());
        }
        commits.push(RebaseRangeCommit {
            id: oid.to_string(),
            summary: summary.to_string(),
        });
    }
    if commits.len() > MAX_REPLAY_COMMITS {
        return Err(format!(
            "Rebase refused: {onto}..HEAD holds more than {MAX_REPLAY_COMMITS} commits"
        )
        .into());
    }
    Ok(commits)
}

/// Lists the linear commits in `onto_commit..HEAD` in oldest-first order for
/// interactive rebase planning. Read-only: validates the repository and
/// revision, rejects merge commits, and enforces [`MAX_REPLAY_COMMITS`].
pub fn list_rebase_commits(
    repo_path: &str,
    onto_commit: &str,
) -> Result<Vec<RebaseRangeCommit>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(onto_commit)?;
    let head = git_text(&repo, &["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_string();
    read_rebase_range(&repo, onto_commit, &head)
}

/// Refuses a rebase plan that is not a permutation of `onto..head`: every
/// commit of the range exactly once, nothing else. Steps may be abbreviated
/// oids or any revision naming a commit; they are resolved before comparing.
fn require_plan_covers_range(
    repo: &std::path::Path,
    onto: &str,
    head: &str,
    steps: &[RebaseStep],
) -> Result<Vec<String>, CommandError> {
    let range: std::collections::HashSet<String> = read_rebase_range(repo, onto, head)?
        .into_iter()
        .map(|commit| commit.id)
        .collect();
    if steps.len() != range.len() {
        return Err(format!(
            "Rebase plan covers {} commit(s) but {onto}..HEAD holds {}; refusing a plan that would drop or add commits",
            steps.len(),
            range.len()
        )
        .into());
    }
    let mut planned = std::collections::HashSet::new();
    let mut resolved_oids = Vec::with_capacity(steps.len());
    for step in steps {
        // The range was listed once above; a step that already spells one of
        // its full object ids is that commit, and asking `rev-parse` again
        // would cost a spawn per step for the answer we hold. Git reads a
        // full-length hex name as the object id itself, ahead of any ref of
        // that name, and `^{commit}` of a commit is the commit, so this is
        // exactly what the spawn would print. Anything else (an abbreviated
        // id, a ref, another spelling) is still resolved by git.
        if range.contains(&step.commit_id) {
            if !planned.insert(step.commit_id.clone()) {
                return Err(format!(
                    "Rebase step {} appears more than once in the plan",
                    step.commit_id
                )
                .into());
            }
            resolved_oids.push(step.commit_id.clone());
            continue;
        }
        let oid = git_text(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", step.commit_id),
            ],
        )
        .map_err(|_| {
            CommandError::from(format!(
                "Rebase step {} does not name a commit",
                step.commit_id
            ))
        })?
        .trim()
        .to_string();
        if !range.contains(&oid) {
            return Err(format!(
                "Rebase step {} is not in {onto}..HEAD; refusing to transplant a foreign commit",
                step.commit_id
            )
            .into());
        }
        if !planned.insert(oid.clone()) {
            return Err(format!(
                "Rebase step {} appears more than once in the plan",
                step.commit_id
            )
            .into());
        }
        resolved_oids.push(oid);
    }
    Ok(resolved_oids)
}

/// Refuses a plan in which a squash or fixup has no kept commit before it, as
/// git does ("cannot 'squash' without a previous commit"). A dropped step is
/// not a commit to fold into: with only drops ahead of it the fold would amend
/// the onto commit itself, a rewritten copy of the base. Pick, reword and edit
/// keep a commit; drop does not.
fn validate_rebase_plan(steps: &[RebaseStep]) -> Result<(), CommandError> {
    let mut has_kept_commit = false;
    for step in steps {
        let folds_into_previous = match step.action {
            RebaseActionKind::Squash => Some("squash"),
            RebaseActionKind::Fixup | RebaseActionKind::FixupAmend => Some("fixup"),
            RebaseActionKind::Pick | RebaseActionKind::Reword(_) | RebaseActionKind::Edit => {
                has_kept_commit = true;
                None
            }
            RebaseActionKind::Drop => None,
        };
        if let Some(verb) = folds_into_previous {
            if !has_kept_commit {
                return Err(format!(
                    "Cannot '{verb}' commit {} without a previous commit to combine into",
                    step.commit_id
                )
                .into());
            }
        }
    }
    Ok(())
}

/// The list of steps for `git rebase -i`, one line per step, with git's
/// `update-ref` for each stacked branch.
///
/// A stacked branch moves to what its commit became. Commits folded into that
/// one still change it, so a branch is moved just before the next commit that
/// is kept. A branch on a dropped commit goes to the commit before it.
fn rebase_todo(
    repo: &Path,
    steps: &[RebaseStep],
    oids: &[String],
    stacked_branches: &[(String, String)],
) -> Result<String, CommandError> {
    fn move_branches(todo: &mut String, waiting: &mut Vec<&str>) {
        for branch in waiting.drain(..) {
            todo.push_str(&format!("update-ref refs/heads/{branch}\n"));
        }
    }
    let mut todo = String::new();
    let mut waiting: Vec<&str> = Vec::new();
    for (step, oid) in steps.iter().zip(oids) {
        let line = match &step.action {
            RebaseActionKind::Pick => format!("pick {oid}\n"),
            RebaseActionKind::Edit => format!("edit {oid}\n"),
            RebaseActionKind::Reword(subject) => reword_line(repo, oid, subject)?,
            // Both keep only the message they fold into, as the dialog has
            // always done; git's `squash` would join the messages.
            RebaseActionKind::Squash | RebaseActionKind::Fixup => format!("fixup {oid}\n"),
            RebaseActionKind::FixupAmend => fixup_amend_line(repo, oid)?,
            RebaseActionKind::Drop => format!("drop {oid}\n"),
        };
        if matches!(
            step.action,
            RebaseActionKind::Pick | RebaseActionKind::Edit | RebaseActionKind::Reword(_)
        ) {
            move_branches(&mut todo, &mut waiting);
        }
        todo.push_str(&line);
        waiting.extend(
            stacked_branches
                .iter()
                .filter(|(_, at)| at == oid)
                .map(|(branch, _)| branch.as_str()),
        );
    }
    move_branches(&mut todo, &mut waiting);
    Ok(todo)
}

/// The step that gives `oid` the subject `new_subject`, keeping its body.
///
/// The new message has to outlive this call, because the rebase can stop before
/// it gets there. So it is written now, as a copy of the commit that differs in
/// its message only, and that copy is what the step names. `reword` rather than
/// `pick`, so that the commit hooks see the message.
fn reword_line(repo: &Path, oid: &str, new_subject: &str) -> Result<String, CommandError> {
    // Through `log`, not `cat-file`: it gives UTF-8 whatever the commit is
    // written in, and leaves out a signature that no longer fits.
    let read = git_text(
        repo,
        &[
            "log",
            "-1",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--date=raw",
            "--format=%T%n%P%n%an <%ae> %ad%n%cn <%ce> %cd%n%B",
            oid,
        ],
    )?;
    let mut fields = read.splitn(5, '\n');
    let (Some(tree), Some(parents), Some(author), Some(committer), Some(original)) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return Err(format!("Cannot read the commit {oid} to reword it").into());
    };
    let message = tidy_message(&reworded_message(original.trim_end(), new_subject));
    if message.contains('\0') {
        return Err("A commit message cannot hold a NUL character".into());
    }
    if message.is_empty() {
        // Nothing to say instead: the commit keeps its message.
        return Ok(format!("pick {oid}\n"));
    }
    let parents: String = parents
        .split_whitespace()
        .map(|parent| format!("parent {parent}\n"))
        .collect();
    let commit =
        format!("tree {tree}\n{parents}author {author}\ncommitter {committer}\n\n{message}");
    let written = git_with_stdin(
        repo,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        commit.as_bytes(),
    )?;
    let written = String::from_utf8_lossy(&written).trim().to_string();
    // `reword` goes through git's editor, which takes lines that look like its
    // own comments out of the message. Such a message is picked as it stands.
    let verb = if holds_comment_line(repo, &message)? {
        "pick"
    } else {
        "reword"
    };
    Ok(format!("{verb} {written}\n"))
}

/// `message` as `git commit -m` records it: no space at the end of a line, no
/// blank lines around it, and one at most between paragraphs.
fn tidy_message(message: &str) -> String {
    let mut tidy = String::with_capacity(message.len() + 1);
    let mut blank = false;
    for line in message.lines().map(str::trim_end) {
        if line.is_empty() {
            blank = !tidy.is_empty();
            continue;
        }
        if std::mem::take(&mut blank) {
            tidy.push('\n');
        }
        tidy.push_str(line);
        tidy.push('\n');
    }
    tidy
}

/// Whether git's editor would read a line of `message` as a comment.
fn holds_comment_line(repo: &Path, message: &str) -> Result<bool, CommandError> {
    let set = git_captured(
        repo,
        &["config", "--get-regexp", r"^core\.comment(char|string)$"],
    )?;
    let set = String::from_utf8_lossy(&set.stdout).into_owned();
    let mut marks: Vec<&str> = set
        .lines()
        .filter_map(|line| Some(line.split_once(' ')?.1))
        .filter(|mark| !mark.is_empty())
        .collect();
    marks.push("#");
    Ok(message
        .lines()
        .any(|line| marks.iter().any(|mark| line.starts_with(mark))))
}

/// The steps of a rebase that is about to start, for git to copy. In the
/// worktree's own Git directory, and gone when this is dropped.
struct RebaseTodoFile {
    path: PathBuf,
}

impl RebaseTodoFile {
    fn write(repo: &Path, todo: &str) -> Result<Self, CommandError> {
        use std::io::Write as _;
        let (git_dir, _) = crate::repository_trust::git_directories(repo)?;
        let path = git_dir.join("gitpulse").join("rebase-todo");
        let written = (|| {
            // One left by a crash. Not opened over: it could be a link by now.
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            std::fs::create_dir_all(git_dir.join("gitpulse"))?;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(todo.as_bytes())
        })();
        let file = Self { path };
        written.map_err(|error| format!("Cannot write the steps of the rebase: {error}"))?;
        Ok(file)
    }
}

impl Drop for RebaseTodoFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Prepared commit message for `git commit --fixup=amend:` / `--fixup=reword:`,
/// stored in the worktree's own Git directory and removed on drop.
struct FixupMessageFile {
    path: PathBuf,
}

impl FixupMessageFile {
    fn write(repo: &Path, message: &str) -> Result<Self, CommandError> {
        use std::io::Write as _;
        let (git_dir, _) = crate::repository_trust::git_directories(repo)?;
        let path = git_dir.join("gitpulse").join("fixup-commit-msg");
        let written = (|| {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            std::fs::create_dir_all(git_dir.join("gitpulse"))?;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(message.as_bytes())
        })();
        let file = Self { path };
        written.map_err(|error| format!("Cannot write the fixup commit message: {error}"))?;
        Ok(file)
    }
}

impl Drop for FixupMessageFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// If `message` starts with an `amend!` header line, returns the replacement
/// message after stripping that header line and any blank lines immediately
/// following it. Returns `None` if `message` is not an `amend!` commit.
pub(crate) fn strip_amend_prefix(message: &str) -> Option<String> {
    let (first_line, rest) = match message.split_once('\n') {
        Some((first, rest)) => (first, rest),
        None => (message, ""),
    };
    let trimmed_first = first_line.trim_start();
    // `split_at_checked`: the sixth byte can sit inside a character.
    let (prefix, after_bang) = trimmed_first.split_at_checked("amend!".len())?;
    if !prefix.eq_ignore_ascii_case("amend!") {
        return None;
    }
    if !after_bang.is_empty() && !after_bang.starts_with(char::is_whitespace) {
        return None;
    }
    let body = rest
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Some(body.trim_end().to_string())
}

/// Emits `fixup -C {oid}\n` for a `FixupAmend` step, falling back to
/// `fixup {oid}\n` when an `amend!` commit has no replacement body after its
/// `amend! <subject>` header line so the target commit never ends up empty.
fn fixup_amend_line(repo: &Path, oid: &str) -> Result<String, CommandError> {
    let raw = git_text(
        repo,
        &[
            "log",
            "-1",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%B",
            oid,
        ],
    )?;
    if let Some(body) = strip_amend_prefix(&raw) {
        if body.trim().is_empty() {
            return Ok(format!("fixup {oid}\n"));
        }
    }
    Ok(format!("fixup -C {oid}\n"))
}

/// Resolves a clone destination the way [`crate::engine::git_cli::sandbox_join_canonical`]
/// resolves in-repo paths: the parent is canonicalized (resolving every
/// existing symlinked prefix, including macOS `/var` → `/private/var`), an
/// existing final component must not be a symlink itself, and whatever exists
/// must stay under the canonical parent. The returned path is what git is told
/// to create, so a symlinked destination can no longer redirect a clone past
/// the directory the caller picked.
fn resolve_clone_destination(dest: &Path) -> Result<PathBuf, CommandError> {
    if !dest.is_absolute() {
        return Err("Clone destination must be an absolute path".into());
    }
    let name = dest.file_name().ok_or_else(|| {
        format!(
            "Clone destination '{}' does not name a directory entry",
            dest.display()
        )
    })?;
    let parent = dest.parent().ok_or_else(|| {
        format!(
            "Clone destination '{}' has no parent directory",
            dest.display()
        )
    })?;
    let parent_canonical = crate::engine::process::canonicalize_plain(parent).map_err(|e| {
        format!(
            "Cannot resolve clone destination parent '{}': {}",
            parent.display(),
            e
        )
    })?;
    match std::fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Clone destination '{}' is a symlink; refusing so the clone cannot land \
                     outside the chosen location",
                    dest.display()
                )
                .into());
            }
            let actual = crate::engine::process::canonicalize_plain(dest).map_err(|e| {
                format!(
                    "Cannot resolve clone destination '{}': {}",
                    dest.display(),
                    e
                )
            })?;
            if !actual.starts_with(&parent_canonical) {
                return Err(format!(
                    "Clone destination '{}' escapes its parent via symlink",
                    actual.display()
                )
                .into());
            }
            Ok(actual)
        }
        // Not yet present: the remaining components stay purely lexical,
        // which is safe because `..`/relative forms were refused above and
        // the parent was resolved through every existing link.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(parent_canonical.join(name))
        }
        Err(error) => Err(format!(
            "Cannot inspect clone destination '{}': {error}",
            dest.display()
        )
        .into()),
    }
}

/// The commit a branch was at when `git branch -d|-D` deleted it, as a full id,
/// read from what Git said ("Deleted branch x (was 1a2b3c4)."). `None` when it
/// says no such thing or the id no longer names one commit.
pub(crate) fn deleted_branch_tip(repo: &Path, said: &str) -> Option<String> {
    let (_, rest) = said.rsplit_once("(was ")?;
    let (short, _) = rest.split_once(')')?;
    validate_oid(short).ok()?;
    let full = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{short}^{{commit}}")],
    )
    .ok()?;
    is_full_oid(full.trim()).then(|| full.trim().to_string())
}

/// Keeps the commit `branch` was deleted at under a backup ref, if that is not the one
/// that landed, and says where it is.
fn keep_commit_made_since_landing(
    repo: &Path,
    branch: &str,
    landed: &str,
    deleted: &str,
) -> Option<String> {
    if deleted == landed {
        return None;
    }
    // Not the name of a backup of the landed commit, which may be a second old.
    let label = format!("{branch}-after-landing");
    // Not asked about: the delete that was judged has happened, and a refusal
    // here would only lose the commit's name.
    let kept =
        match crate::engine::worktree::create_branch_backup_ref(repo, &label, deleted, &mut |_| {
            Ok(())
        }) {
            Ok(kept) => format!("is kept at {kept}"),
            Err(why) => format!("could not be kept under a name: {}", why.into_message()),
        };
    Some(format!(
        "{branch} was deleted at a commit made after the one that landed. That commit {kept}. To get the branch back, run: git branch {} {deleted}",
        shell_quote(branch)
    ))
}

/// Journals the tip SHA of a branch [`GitWriter::delete_branch`] just deleted.
///
/// Gate rows authorise the request; this row is the restore record. `before_ref`
/// holds the tip so `create_branch(name, tip)` can put the ref back after the
/// in-memory Undo toast is gone.
pub(crate) fn record_deleted_branch_tip(
    repo_path: &str,
    branch_name: &str,
    tip: &str,
    argv: &[String],
) {
    BranchDeleteJournal::resolve(repo_path).record(
        &GitWriter::argv_refs(argv),
        branch_name,
        tip,
        crate::ledger::Outcome::Ok,
    );
}

/// Journals how a commit-graph write ended. The gate's row authorises the
/// click; this one records what the run did (`written`, `cancelled`,
/// `timed_out` or `failed`). Through [`crate::ledger::record`], so a ledger
/// outage never blocks or fails the write.
fn record_commit_graph_write(
    repo: &Path,
    common: &Path,
    argv: &[String],
    ended: &str,
    elapsed: std::time::Duration,
) {
    record_clicked_write(
        repo,
        common,
        argv,
        "commit_graph.write",
        ended == "written",
        ended,
        elapsed,
    );
}

/// Journals how one user-clicked, gated write ended: the shared tail of the
/// commit-graph write and the tuning apply, so the two cannot drift in what a
/// ledger row carries. `ok` decides the row's outcome; `ended` is the word the
/// detail records (`written`, `applied`, `cancelled`, `timed_out`, `failed`).
pub(crate) fn record_clicked_write(
    repo: &Path,
    common: &Path,
    argv: &[String],
    kind: &str,
    ok: bool,
    ended: &str,
    elapsed: std::time::Duration,
) {
    let repo_text = repo.to_string_lossy().into_owned();
    let address = crate::ledger::bindings::repository_address(&repo_text).ok();
    let anchor = address
        .as_ref()
        .map(|address| address.anchor.clone())
        .unwrap_or_else(|| repo_text.clone());
    let worktree = address
        .and_then(|address| (address.worktree != address.anchor).then_some(address.worktree));
    let _ = crate::ledger::record(crate::ledger::Draft {
        repo_path: anchor,
        worktree_path: worktree,
        actor_kind: Some(crate::ledger::ActorKind::Human),
        action: crate::ledger::action_for_argv(&GitWriter::argv_refs(argv)),
        object: Some(common.to_string_lossy().into_owned()),
        argv_json: serde_json::to_string(argv).ok(),
        outcome: Some(if ok {
            crate::ledger::Outcome::Ok
        } else {
            crate::ledger::Outcome::Failed
        }),
        detail_json: serde_json::to_string(&serde_json::json!({
            "phase": "mutate",
            "kind": kind,
            "ended": ended,
            "elapsed_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        }))
        .ok(),
        ..Default::default()
    });
}

/// Where a repository's branch-delete rows go, resolved once so a batch of
/// deletes does not re-resolve the ledger address per branch.
///
/// Writes through [`crate::ledger::record`] so a ledger outage never blocks
/// the delete itself.
pub(crate) struct BranchDeleteJournal {
    repo: String,
    worktree: Option<String>,
}

impl BranchDeleteJournal {
    pub(crate) fn resolve(repo_path: &str) -> Self {
        let address = crate::ledger::bindings::repository_address(repo_path).ok();
        let repo = address
            .as_ref()
            .map(|address| address.anchor.clone())
            .unwrap_or_else(|| repo_path.to_string());
        let worktree = address
            .and_then(|address| (address.worktree != address.anchor).then_some(address.worktree));
        Self { repo, worktree }
    }

    /// One row for one delete that ran: `argv` is what ran, `outcome` what
    /// git reported, `tip` the commit the branch pointed at beforehand.
    pub(crate) fn record(
        &self,
        argv: &[&str],
        branch_name: &str,
        tip: &str,
        outcome: crate::ledger::Outcome,
    ) {
        let _ = crate::ledger::record(crate::ledger::Draft {
            repo_path: self.repo.clone(),
            worktree_path: self.worktree.clone(),
            actor_kind: Some(crate::ledger::ActorKind::Human),
            action: crate::ledger::action_for_argv(argv),
            object: Some(branch_name.to_string()),
            argv_json: serde_json::to_string(argv).ok(),
            outcome: Some(outcome),
            before_ref: Some(tip.to_string()),
            detail_json: Some(r#"{"phase":"mutate","kind":"branch.delete"}"#.to_string()),
            ..Default::default()
        });
    }
}

/// True when `branch_name` is the branch the repository's HEAD resolves to by
/// default: the primary remote's HEAD branch first, then conventional
/// main/master/trunk/develop — the same resolution `list_branches` uses.
///
/// `Err` when a read the answer depends on produced none (a refused spawn, a
/// deadline, an unreadable `origin/HEAD`): an unknown is never "not the
/// default", so a destructive caller refuses. Reads the repository afresh
/// rather than through the memoized default base, which would answer from
/// before the read started failing.
pub(crate) fn is_default_branch(repo: &Path, branch_name: &str) -> Result<bool, CommandError> {
    let base = crate::engine::git_reader::compute_default_base(repo).checked()?;
    Ok(base.base.is_some_and(|(short, _)| short == branch_name))
}

/// True when any worktree of `repo` (including the main one) has
/// `branch_name` checked out.
pub(crate) fn is_checked_out_in_any_worktree(
    repo: &Path,
    branch_name: &str,
) -> Result<bool, CommandError> {
    Ok(checked_out_branches(repo)?.contains(branch_name))
}

/// Short names of every local branch checked out in any worktree of `repo`
/// (including the main one), from a single `git worktree list`.
pub(crate) fn checked_out_branches(repo: &Path) -> Result<HashSet<String>, CommandError> {
    Ok(crate::engine::worktree::read_worktree_entries(repo)?
        .into_iter()
        .filter_map(|entry| entry.branch)
        .collect())
}

/// Rewrites only the subject line of a commit message, keeping the body —
/// including its blank-line separation from the subject — intact.
///
/// Canonical for the crate: the rebase argv preview in [`crate::commands`]
/// must compose the very message this writer will pass to git, so it calls
/// this rather than mirroring it — a second copy could drift and make the
/// gate approve an argv that differs from the one executed.
pub(crate) fn reworded_message(original: &str, new_subject: &str) -> String {
    match original.split_once('\n') {
        Some((_, rest)) => format!("{new_subject}\n{rest}"),
        None => new_subject.to_string(),
    }
}

/// Rejects clone URLs whose transport could execute local commands.
///
/// Allowlist (`repository_trust::url_shape`): `http(s)://`, `ssh://`, `git://`, `ftp(s)://`, `file://`, plus
/// bare local paths (absolute or relative) and scp-like `user@host:path`
/// shorthand. Everything else is refused — notably git's pseudo-transports,
/// where `<scheme>::<args>` hands the argument string to an arbitrary helper
/// (`ext::sh -c <cmd>` executes it through /bin/sh). A leading `-` is refused
/// so a URL can never be parsed as a git option.
pub fn validate_clone_url(url: &str) -> Result<(), CommandError> {
    if url.is_empty() || url.contains('\0') || url.chars().any(|c| c.is_control()) {
        return Err("Invalid clone URL".into());
    }
    if url.starts_with('-') {
        return Err("Clone URL must not start with '-'".into());
    }
    // The shape comes from the inert-admission allowlist, so a URL this accepts
    // is one that check would also vouch for: a `scheme://` git has no handler
    // of its own for runs `git-remote-<scheme>` from PATH, as a `<scheme>::`
    // pseudo-transport does. Local paths and scp-like syntax are plain.
    match crate::repository_trust::url_shape(url) {
        crate::repository_trust::UrlShape::Plain => Ok(()),
        crate::repository_trust::UrlShape::Helper | crate::repository_trust::UrlShape::Unknown => {
            let scheme = url.split(':').next().unwrap_or("");
            Err(format!(
                "Clone URL uses unsupported transport '{scheme}': use http(s), ssh, git, ftp(s), \
                 file, or a local path"
            )
            .into())
        }
    }
}

/// Condenses raw git stderr for user-facing mutation errors: drops the
/// advisory `hint:` lines (they prescribe terminal commands this client does
/// not expose, e.g. `git rebase --continue`), collapses whitespace runs, and
/// caps the length so a pathological failure cannot flood the UI banner.
pub(crate) fn summarize_git_failure(raw: &str) -> String {
    let meaningful: String = raw
        .lines()
        .filter(|line| !line.trim_start().starts_with("hint:"))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    const CAP: usize = 400;
    if meaningful.chars().count() <= CAP {
        meaningful
    } else {
        let truncated: String = meaningful.chars().take(CAP).collect();
        format!("{truncated}…")
    }
}

const PUSH_DETACHED: &str = "Cannot push: HEAD is detached. Check out a branch, then push.";
const PUSH_NO_REMOTES: &str = "This repository has no remotes. Add a remote before pushing.";
const PUSH_UPSTREAM_UNKNOWN: &str = "Cannot push: the upstream could not be determined";

/// What a read of one git config key reported, before any caller decides what
/// absence means.
///
/// `git config --get` exits 1 for a key that is unset, and also for a key git
/// refuses as invalid; the second prints to stderr, so exit 1 with output on
/// stderr is a failed read, not an absent key. Every other non-zero exit, a
/// stream cut short, and a cancelled run are failed reads too. The value is
/// returned as git printed it, trimmed: an empty value is `Some("")`, which is
/// not the same answer as `None`.
fn config_get_outcome(name: &str, run: BoundedRun) -> Result<Option<String>, CommandError> {
    let run = run.require_complete("git config")?;
    if run.cancelled {
        return Err(format!("Reading {name} from git config was cancelled").into());
    }
    match run.status_code {
        0 => Ok(Some(
            String::from_utf8_lossy(&run.stdout).trim().to_string(),
        )),
        1 if String::from_utf8_lossy(&run.stderr).trim().is_empty() => Ok(None),
        code => Err(format!(
            "Could not read {name} from git config (exit {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

pub(crate) fn config_get_exact(repo: &Path, name: &str) -> Result<Option<String>, CommandError> {
    config_get_outcome(name, git_captured(repo, &["config", "--get", name])?)
}

/// Configured external `merge.tool` status for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergetoolConfig {
    pub configured: bool,
    pub tool: Option<String>,
}

/// Side to keep when bulk-resolving conflicted paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BulkResolveSide {
    Ours,
    Theirs,
}

/// Per-file failure recorded during a bulk conflict resolution batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkResolveFileError {
    pub path: String,
    pub error: String,
}

/// Structured summary of a bulk conflict resolution batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkResolveConflictsOutcome {
    pub op_snapshot_ref: String,
    pub resolved: Vec<String>,
    pub failed: Vec<BulkResolveFileError>,
}

/// Parses `git ls-files -u -z` output into a map from normalized relative path
/// to the set of present unmerged index stages (`1` = base, `2` = ours, `3` = theirs).
fn parse_unmerged_stages(raw: &str) -> HashMap<String, HashSet<u8>> {
    let mut map: HashMap<String, HashSet<u8>> = HashMap::new();
    for record in raw.split('\0') {
        if record.is_empty() {
            continue;
        }
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let Some(stage_str) = meta.split_whitespace().nth(2) else {
            continue;
        };
        if let Ok(stage) = stage_str.parse::<u8>() {
            map.entry(path.to_string()).or_default().insert(stage);
        }
    }
    map
}

impl GitWriter {
    /// Reads `merge.tool` for the repository and returns the tool name and configured status.
    pub fn get_mergetool_config(repo_path: &str) -> Result<MergetoolConfig, CommandError> {
        let repo = validate_repo(repo_path)?;
        let raw = config_get_exact(&repo, "merge.tool")?;
        let tool = raw.and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        Ok(MergetoolConfig {
            configured: tool.is_some(),
            tool,
        })
    }

    /// Git's argv for opening the configured external merge tool on one file.
    /// The command judges this line and [`Self::launch_mergetool`] spawns it, so
    /// the judged line is the run line.
    pub fn launch_mergetool_argv(file_path: &str) -> HostCommand {
        HostCommand::git(["mergetool", "--no-prompt", "--"]).path(file_path)
    }

    /// Validates `repo_path` and `file_path`, verifies `merge.tool` is configured,
    /// and spawns [`Self::launch_mergetool_argv`] detached without blocking.
    pub fn launch_mergetool(repo_path: &str, file_path: &str) -> Result<String, CommandError> {
        let repo = validate_repo(repo_path)?;
        if file_path.trim().is_empty() {
            return Err("File path must not be empty".into());
        }
        sandbox_join(&repo, file_path)?;
        let cfg = Self::get_mergetool_config(repo_path)?;
        let Some(tool) = cfg.tool else {
            return Err(
                "No external merge tool is configured. Configure one with: git config merge.tool <tool>"
                    .into(),
            );
        };
        let argv = Self::launch_mergetool_argv(file_path);
        crate::engine::git_cli::git_spawn_detached(&repo, &Self::argv_refs(&argv)[1..])?;
        Ok(tool)
    }

    /// Resolves multiple conflicted files as `Ours` or `Theirs` under `worktree_mutation_lock`.
    /// Records one pre-operation undo snapshot before mutating any file, handles delete/modify
    /// conflicts via stage inspection (`git rm -f` when the chosen side deleted the path), and
    /// collects per-file successes and failures without aborting valid paths.
    ///
    /// The caller has judged the checkout line. `gate` judges the add and removal lines, which
    /// depend on the index, for the whole selection before the first write, so a refusal leaves
    /// the index, the files and the op log as they were.
    pub(crate) fn bulk_resolve_conflicts_with_gate(
        repo_path: &str,
        paths: &[String],
        side: BulkResolveSide,
        gate: crate::engine::worktree::GitWriteGate<'_>,
    ) -> Result<BulkResolveConflictsOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let literal = literal_paths(&repo, paths)?;
        let wt_lock = worktree_mutation_lock(&repo);
        let _wt_guard = wt_lock.lock()?;

        let (side_flag, target_stage, side_label) = match side {
            BulkResolveSide::Ours => ("--ours", 2u8, "ours"),
            BulkResolveSide::Theirs => ("--theirs", 3u8, "theirs"),
        };

        let ls_raw = git_text(&repo, &["ls-files", "-u", "-z"])?;
        let stages_by_path = parse_unmerged_stages(&ls_raw);

        let mut failed = Vec::new();
        // A side that has the path is checked out and staged; a side that
        // deleted it removes the file. Which one runs is known only from the
        // index, so it is decided here, under the lock, before anything is
        // judged: a removal must never pass the gate as a checkout.
        let mut keep: Vec<String> = Vec::new();
        let mut remove: Vec<String> = Vec::new();
        // (literal path, whether the chosen side has it), in the order asked for.
        let mut plan: Vec<(&str, bool)> = Vec::new();
        for literal_path in &literal {
            let raw_path = literal_path
                .strip_prefix(":(literal)")
                .unwrap_or(literal_path.as_str());
            let Some(stages) = stages_by_path.get(raw_path) else {
                failed.push(BulkResolveFileError {
                    path: raw_path.to_string(),
                    error: "File is not in a conflicted (unmerged) state".to_string(),
                });
                continue;
            };

            let kept = stages.contains(&target_stage);
            plan.push((literal_path, kept));
            if kept { &mut keep } else { &mut remove }.push(literal_path.clone());
        }
        if plan.is_empty() {
            return Err("None of the selected files is in a conflicted (unmerged) state".into());
        }

        let checkout: [&'static str; 3] = ["checkout", side_flag, "--"];
        let add: [&'static str; 2] = ["add", "--"];
        let rm: [&'static str; 3] = ["rm", "-f", "--"];
        // git runs once per path, so one path's failure is that path's alone.
        // The gate judges the same subcommand and flags over the same files,
        // in bounded lines, and every line before the first write. It is given
        // the paths as git gets them, `:(literal)` included: a file named
        // `.e*` is judged as that file, not as a pattern.
        for (verb, selected, most) in [
            (&add[..], &keep, MAX_INDEX_CHUNK_PATHS),
            (&rm[..], &remove, MAX_GATED_DISCARD_PATHS),
        ] {
            let opening: Vec<&'static str> =
                std::iter::once("git").chain(verb.iter().copied()).collect();
            for part in selected.chunks(most) {
                for paths in index_chunks(&[], part) {
                    let line = paths
                        .iter()
                        .fold(HostCommand::literals(&opening), |line, path| {
                            line.pathspec(path)
                        });
                    gate(&line.line())?;
                }
            }
        }

        let op_snapshot = Self::record_op_snapshot(
            repo_path,
            &format!("bulk-resolve-conflicts ({side_label})"),
            None,
            None,
            &OpAsk::default(),
        )?;

        let run = |verb: &[&str], path: &str| {
            let args: Vec<&str> = verb.iter().copied().chain(std::iter::once(path)).collect();
            git_text(&repo, &args)
        };
        let mut resolved = Vec::new();
        for (literal_path, kept) in plan {
            let raw_path = literal_path
                .strip_prefix(":(literal)")
                .unwrap_or(literal_path);
            let step_result = if kept {
                run(&checkout, literal_path).and_then(|_| run(&add, literal_path))
            } else {
                run(&rm, literal_path)
            };

            match step_result {
                Ok(_) => resolved.push(raw_path.to_string()),
                Err(err) => failed.push(BulkResolveFileError {
                    path: raw_path.to_string(),
                    error: err.message().to_string(),
                }),
            }
        }

        Ok(BulkResolveConflictsOutcome {
            op_snapshot_ref: op_snapshot.op_ref,
            resolved,
            failed,
        })
    }
}

/// Whether a branch publishes somewhere by its own configuration.
#[derive(Debug, PartialEq, Eq)]
enum BranchUpstream {
    /// `branch.<name>.remote` and `branch.<name>.merge` are both set. Git, not
    /// GitPulse, decides what a bare `git push` does with them, whether or not
    /// the tracking ref exists yet and whether or not the remote still does.
    Configured,
    /// Neither key is set: git read the configuration and found no upstream.
    Unconfigured,
}

/// Reads a branch's upstream from its configuration. `Err` is the third answer,
/// "could not be determined": a failed read, or a configuration that sets only
/// part of an upstream (one key, or an empty value). Neither may be planned as
/// an unpublished branch, because `-u <default remote> <branch>` would send the
/// branch to a remote it was not configured for and rewrite its upstream.
fn branch_upstream(repo: &Path, branch: &str) -> Result<BranchUpstream, CommandError> {
    let read = |key: &str| {
        let name = format!("branch.{branch}.{key}");
        config_get_exact(repo, &name).map_err(|err| {
            CommandError::from(format!(
                "{PUSH_UPSTREAM_UNKNOWN} of `{branch}`: {}",
                err.message()
            ))
        })
    };
    let remote = read("remote")?;
    let merge = read("merge")?;
    let set = |value: &Option<String>| value.as_deref().is_some_and(|text| !text.trim().is_empty());
    match (&remote, &merge) {
        (None, None) => Ok(BranchUpstream::Unconfigured),
        _ if set(&remote) && set(&merge) => Ok(BranchUpstream::Configured),
        _ => Err(format!(
            "{PUSH_UPSTREAM_UNKNOWN} of `{branch}`: its upstream is only partly configured \
             (branch.{branch}.remote and branch.{branch}.merge must both be set, or both \
             removed). Fix the configuration or name the remote to push to."
        )
        .into()),
    }
}

/// The branch HEAD is on; `None` when HEAD is detached. The name is not
/// validated for argv here: a branch that is only read for its configuration
/// is never put on a command line, and the callers that do put it there
/// validate it themselves.
fn read_head_branch(repo: &Path) -> Result<Option<String>, CommandError> {
    crate::engine::git_reader::head_branch_name(repo)
}

/// Remote to publish an unpublished branch to when the caller did not name one.
///
/// Priority: `checkout.defaultRemote` when it names a configured remote,
/// `origin` when it exists, a lone remote, else a refusal naming the choices.
/// Never invents `origin` — `git push -u origin …` against a missing remote is
/// the same class of raw fatal this path exists to replace.
fn unpublished_push_remote(repo: &Path) -> Result<String, CommandError> {
    let remotes = crate::engine::remotes::list_names(repo)?;
    if remotes.is_empty() {
        return Err(PUSH_NO_REMOTES.into());
    }
    if let Some(configured) = config_get_exact(repo, "checkout.defaultRemote")? {
        if remotes.contains(&configured) {
            return Ok(configured);
        }
    }
    if remotes.iter().any(|remote| remote == "origin") {
        return Ok("origin".into());
    }
    if let [only] = remotes.as_slice() {
        return Ok(only.clone());
    }
    Err(format!(
        "This branch has no upstream. Waylode cannot choose among remotes {} — specify one to push.",
        remotes.join(", ")
    ).into())
}

/// The pair a force push carries. A bare `--force-with-lease` compares against
/// the remote-tracking ref, which a background fetch moves to commits the user
/// never saw; `--force-if-includes` additionally requires that the local
/// branch contain that ref's tip, so the lease cannot be satisfied by a fetch.
const FORCE_PUSH_FLAGS: [&str; 2] = ["--force-with-lease", "--force-if-includes"];

/// Safe, non-force flags that [`PushOptions`] may append to a planned push.
const SAFE_PUSH_FLAGS: [&str; 2] = ["--follow-tags", "--atomic"];

fn is_push_flag(arg: &str) -> bool {
    arg == "-u" || FORCE_PUSH_FLAGS.contains(&arg) || SAFE_PUSH_FLAGS.contains(&arg)
}

/// Fails closed: a force push without `--force-if-includes` is the unsafe
/// shape, so a git that lacks it, or could not be probed, refuses the push.
///
/// An old git and an unprobed one are different answers. A git that reported a
/// version below 2.30 is told to update. Any other probe outcome says the
/// version could not be read just now; when the probe was shed under load, the
/// refusal is that deferral's own message, so the frontend's retry classifier
/// reads it as `deferred_under_load` rather than as a terminal failure.
fn require_force_if_includes(
    preflight: &crate::engine::git_cli::GitPreflight,
) -> Result<(), CommandError> {
    use crate::engine::git_cli::{supports, GitPreflightStatus};
    use crate::engine::process::is_deferred_under_load;
    if supports(preflight, crate::engine::git_cli::FORCE_IF_INCLUDES) {
        return Ok(());
    }
    if preflight.status == GitPreflightStatus::Outdated {
        // Outdated is relative to GitPulse's own floor, which is above 2.30:
        // a 2.30 to 2.35 git has the flag and is refused for the floor.
        let found = preflight
            .version
            .as_deref()
            .and_then(crate::engine::git_cli::parse_git_version);
        return Err(match found {
            Some((major, minor, patch))
                if (major, minor, patch) >= crate::engine::git_cli::FORCE_IF_INCLUDES =>
            {
                let (min_major, min_minor, _) = crate::engine::git_cli::MIN_GIT_VERSION;
                format!(
                    "Force push is refused because this Git ({major}.{minor}.{patch}) is below \
                     Waylode's minimum, Git {min_major}.{min_minor}. {} Update Git, then \
                     restart Waylode.",
                    preflight.message.as_deref().unwrap_or_default()
                )
                .into()
            }
            _ => "Force push needs `--force-if-includes`, which requires Git 2.30 or newer, and \
                  this Git is older. Update Git, then restart Waylode."
                .to_string()
                .into(),
        });
    }
    let detail = preflight
        .message
        .as_deref()
        .unwrap_or("no version was reported");
    let detail = detail.trim_prefix("Git could not be checked yet: ");
    if is_deferred_under_load(detail) {
        return Err(detail.to_string().into());
    }
    Err(format!(
        "Force push needs `--force-if-includes` (Git 2.30 or newer), but Git's version could not \
         be checked just now: {detail}"
    )
    .into())
}

/// A branch given to a push: a valid ref name that is not refspec syntax.
fn validate_push_branch(name: &str) -> Result<(), CommandError> {
    validate_short_ref_name(name)?;
    if name.starts_with('+') || name.contains(':') {
        return Err(format!(
            "Refusing to push `{name}`: a push takes a plain branch name, and a leading `+` \
             or a `:` is refspec syntax (`+` forces the push without a lease)."
        )
        .into());
    }
    Ok(())
}

/// A planned push that forces, as a command Waylode may vouch for: only one
/// that names its remote and one branch, and never a branch that is protected.
/// `None` for every other push, which is then judged on its words alone.
pub(crate) fn force_push_command(repo: &Path, args: &[String]) -> Option<HostCommand> {
    let rest = args.strip_prefix(&["push".to_string()])?;
    let rest = rest.strip_prefix(&FORCE_PUSH_FLAGS.map(String::from))?;
    let (follow_tags, rest) = match rest.split_first() {
        Some((first, rest)) if first == "--follow-tags" => (true, rest),
        _ => (false, rest),
    };
    let (atomic, rest) = match rest.split_first() {
        Some((first, rest)) if first == "--atomic" => (true, rest),
        _ => (false, rest),
    };
    let (track, rest) = match rest.split_first() {
        Some((first, rest)) if first == "-u" => (true, rest),
        _ => (false, rest),
    };
    let [remote, branch] = rest else {
        return None;
    };
    // `heads/main` is main to git, so a name that starts with a ref namespace
    // is no plain branch. A configuration that cannot be read protects it.
    let namespace = branch.split('/').next().unwrap_or_default();
    let protected = matches!(branch.as_str(), "main" | "master" | "HEAD")
        // A name may start with `+`, and in a push that is not part of the name.
        || branch.starts_with('+')
        || ["refs", "heads", "tags", "remotes"].contains(&namespace.to_lowercase().as_str())
        || !matches!(
            crate::engine::land_queue::ci_toml_protected_branch_reason(repo, branch),
            Ok(None)
        )
        || !matches!(pushed_elsewhere(repo, remote, branch), Ok(None));
    (!protected).then(|| {
        HostCommand::git(["push", FORCE_PUSH_FLAGS[0], FORCE_PUSH_FLAGS[1]])
            .word_if(follow_tags, "--follow-tags")
            .word_if(atomic, "--atomic")
            .word_if(track, "-u")
            .reference(remote)
            .reference(branch)
    })
}

/// What git's configuration makes of `git push <remote> <branch>` when that is not
/// the plain push of that branch the words say: a push refspec of the remote's sends
/// it to another name or forces it, or `push.default=upstream` sends it to the branch
/// it tracks. `None` when it lands where it says.
fn pushed_elsewhere(
    repo: &Path,
    remote: &str,
    branch: &str,
) -> Result<Option<String>, CommandError> {
    let name = format!("refs/heads/{branch}");
    let key = format!("remote.{remote}.push");
    let run = git_captured(repo, &["config", "--get-all", &key])?;
    let refspecs = config_get_outcome(&key, run)?.unwrap_or_default();
    // None applies to a branch that is excluded, except one with a `*` that renames: some
    // versions of git (2.43) still apply that one.
    let excluded = refspecs.lines().any(|spec| {
        let from = spec.strip_prefix('^');
        from.is_some_and(|from| wildcard(from, &name).is_some())
    });
    let mut mapped = refspecs
        .lines()
        .filter_map(|spec| mapped_by(spec, &name).map(|(forced, to)| (spec, forced, to)));
    // Git takes the first one that applies, and only then looks at `push.default`.
    if let Some((_, forced, to)) = mapped
        .next()
        .filter(|(spec, _, to)| !excluded || (spec.contains('*') && *to != name))
    {
        if to == branch {
            // Git looks a short name up among the refs the remote has.
            return Ok(Some(format!(
                "sends it to the short name {to}, which can be another ref there ({key})"
            )));
        }
        if to != name {
            return Ok(Some(format!("sends it somewhere else, to {to} ({key})")));
        }
        if forced {
            return Ok(Some(format!(
                "forces it, over commits you may not have seen ({key})"
            )));
        }
        return Ok(None);
    }
    let upstream = config_get_exact(repo, "push.default")?
        .is_some_and(|mode| matches!(mode.as_str(), "upstream" | "tracking"));
    if !upstream {
        return Ok(None);
    }
    Ok(config_get_exact(repo, &format!("branch.{branch}.merge"))?
        .filter(|merge| *merge != name)
        .map(|merge| format!("sends it somewhere else, to {merge} (push.default)")))
}

/// Whether the push refspec `spec` applies to a push that names the branch `name`
/// alone, as git looks it up: by the full name on its left side, which may hold one
/// `*`. One with a single side (`HEAD`), `:` and an exclusion never do. The answer is
/// whether it forces, and where it sends the branch.
fn mapped_by(spec: &str, name: &str) -> Option<(bool, String)> {
    let (forced, spec) = match spec.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, spec),
    };
    let (from, to) = spec.split_once(':').filter(|(_, to)| !to.is_empty())?;
    let kept = wildcard(from, name)?;
    Some((forced, to.replacen('*', kept, 1)))
}

/// What the one `*` of `pattern` stands for in `name`: empty without one, and `None`
/// when it does not match.
fn wildcard<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        Some((before, after)) => name.strip_prefix(before)?.strip_suffix(after),
        None => (pattern == name).then_some(""),
    }
}

/// Refuses a push that would not be the one its words say ([`pushed_elsewhere`]):
/// `git push origin feat` can write `main`.
fn refuse_pushed_elsewhere(repo: &Path, remote: &str, branch: &str) -> Result<(), CommandError> {
    let Some(what) = pushed_elsewhere(repo, remote, branch)? else {
        return Ok(());
    };
    Err(format!(
        "Nothing was pushed: when `{branch}` is pushed to {remote}, Git's configuration {what}. \
         Change that setting, or push the branch yourself in a terminal."
    )
    .into())
}

/// Checks a push of `branch` to the remote `remote` that names both.
fn check_named_push(repo: &Path, remote: &str, branch: &str) -> Result<(), CommandError> {
    crate::engine::remotes::require_configured(repo, remote)?;
    validate_agent_ref_name(remote)?;
    validate_push_branch(branch)?;
    refuse_pushed_elsewhere(repo, remote, branch)
}

/// The remote and branch a bare push would write, when nothing in the
/// configuration sends it anywhere else: the current branch's own upstream, of
/// the same name. A push that rewrites history then names what it rewrites.
fn upstream_of_the_same_name(
    repo: &Path,
    branch: &str,
) -> Result<Option<(String, String)>, CommandError> {
    let get = |key: &str| config_get_exact(repo, key);
    let Some(remote) = get(&format!("branch.{branch}.remote"))? else {
        return Ok(None);
    };
    let elsewhere = get(&format!("branch.{branch}.pushRemote"))?.is_some()
        || get("remote.pushDefault")?.is_some()
        || get(&format!("remote.{remote}.push"))?.is_some()
        || get(&format!("remote.{remote}.mirror"))?.is_some()
        || get("push.default")?
            .is_some_and(|mode| !matches!(mode.as_str(), "simple" | "upstream" | "current"))
        || get(&format!("branch.{branch}.merge"))?.as_deref()
            != Some(&format!("refs/heads/{branch}"));
    if elsewhere || !crate::engine::remotes::list_names(repo)?.contains(&remote) {
        return Ok(None);
    }
    Ok(Some((remote, branch.to_string())))
}

fn plan_push_argv(
    repo: &Path,
    remote: Option<&str>,
    branch: Option<&str>,
    force: bool,
    options: PushOptions,
) -> Result<Vec<String>, CommandError> {
    let mut args = vec!["push".to_string()];
    if force {
        require_force_if_includes(&crate::engine::git_cli::git_preflight())?;
        args.extend(FORCE_PUSH_FLAGS.map(String::from));
    }
    if options.follow_tags {
        args.push("--follow-tags".to_string());
    }
    if options.atomic {
        args.push("--atomic".to_string());
    }
    match (remote, branch) {
        (None, None) => {
            let branch = read_head_branch(repo)?.ok_or_else(|| PUSH_DETACHED.to_string())?;
            if branch_upstream(repo, &branch)? == BranchUpstream::Unconfigured {
                // The same rule as for a branch that is named: a remote chosen
                // with `pushRemote` or `remote.pushDefault` counts here too.
                let remote = implicit_push_remote(repo, &branch)?;
                validate_agent_ref_name(&remote)?;
                validate_push_branch(&branch)?;
                refuse_pushed_elsewhere(repo, &remote, &branch)?;
                args.push("-u".into());
                args.push(remote);
                args.push(branch);
            } else if force {
                if let Some((remote, branch)) = upstream_of_the_same_name(repo, &branch)? {
                    validate_agent_ref_name(&remote)?;
                    validate_push_branch(&branch)?;
                    args.extend([remote, branch]);
                }
            }
        }
        (Some(remote), None) => {
            crate::engine::remotes::require_configured(repo, remote)?;
            validate_agent_ref_name(remote)?;
            args.push(remote.to_string());
        }
        (Some(remote), Some(branch)) => {
            check_named_push(repo, remote, branch)?;
            args.push(remote.to_string());
            args.push(branch.to_string());
        }
        (None, Some(branch)) => {
            // git reads a lone word after `push` as the repository, so a
            // branch given without a remote must never be emitted alone: it
            // would turn any caller-supplied word into a push target. The
            // remote is resolved explicitly, from a configured name.
            let remote = unconfirmed_push_remote(repo, branch)?;
            // `HEAD` names whatever is checked out, so it has no upstream of
            // its own to set. A half-written upstream is the person's to fix.
            if branch != "HEAD"
                && matches!(
                    branch_upstream(repo, branch),
                    Ok(BranchUpstream::Unconfigured)
                )
            {
                args.push("-u".into());
            }
            args.push(remote);
            args.push(branch.to_string());
        }
    }
    Ok(args)
}

/// The remote a push of `branch` goes to when nobody was shown it first. A
/// branch without a remote of its own is refused when the checked-out branch
/// pushes to another one than it would: either could be the one meant, and
/// publishing to the wrong one cannot be taken back. The remote of the branch it
/// was started from ([`start_point`]) is not its own.
fn unconfirmed_push_remote(repo: &Path, branch: &str) -> Result<String, CommandError> {
    validate_push_branch(branch)?;
    let remote = implicit_push_remote(repo, branch)?;
    validate_agent_ref_name(&remote)?;
    refuse_pushed_elsewhere(repo, &remote, branch)?;
    let choose = |remote: &str| {
        let key = shell_quote(&format!("branch.{branch}.pushRemote"));
        format!("`git config {key} {}`", shell_quote(remote))
    };
    let mut why = "has no remote of its own".to_string();
    if let Some((key, _)) = configured_push_remote(repo, branch)? {
        let started = if key == format!("branch.{branch}.remote") {
            start_point(repo, &remote, branch)?
        } else {
            None
        };
        let Some(started) = started else {
            return Ok(remote);
        };
        why = format!("only started from {started}");
        let refused = match unpublished_push_remote(repo) {
            Ok(usual) if usual == remote => None,
            Ok(usual) => Some(format!(
                "a branch without a remote goes to {usual}. Choose one with {} or {}",
                choose(&remote),
                choose(&usual)
            )),
            Err(_) => Some(format!(
                "this repository has other remotes. Choose {remote} with {}, or name another \
                 one there",
                choose(&remote)
            )),
        };
        if let Some(refused) = refused {
            return Err(format!(
                "Nothing was pushed: `{branch}` {why}. It would go to {remote}, but {refused}, \
                 then push again."
            )
            .into());
        }
    }
    let Some(head) = read_head_branch(repo)? else {
        return Ok(remote);
    };
    match configured_push_remote(repo, &head)? {
        // A setting that names no remote of this repository, such as the URL
        // of someone's fork, is not a place this branch could have meant.
        Some((_, used))
            if used != remote && crate::engine::remotes::list_names(repo)?.contains(&used) =>
        {
            Err(format!(
                "Nothing was pushed: `{branch}` {why}. It would go to {remote}, \
                 but the checked-out branch `{head}` pushes to {used}. Choose one with \
                 {} or {}, then push again.",
                choose(&remote),
                choose(&used)
            )
            .into())
        }
        _ => Ok(remote),
    }
}

/// The branch of `remote` that `branch` was started from, when that is all its
/// configured remote stands for: `git switch -c feat upstream/main` sets it, and
/// says nothing of where `feat` is published. `None` for a branch that tracks
/// its own name, and for one that is already on `remote`.
fn start_point(repo: &Path, remote: &str, branch: &str) -> Result<Option<String>, CommandError> {
    let Some(merge) = config_get_exact(repo, &format!("branch.{branch}.merge"))?
        .filter(|merge| *merge != format!("refs/heads/{branch}"))
    else {
        return Ok(None);
    };
    let there = format!("refs/remotes/{remote}/{branch}");
    let seen = git_text(repo, &["for-each-ref", "--format=%(refname)", &there])?;
    if seen.lines().any(|line| line.trim() == there) {
        return Ok(None);
    }
    let merge = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
    Ok(Some(format!("{remote}/{merge}")))
}

/// The setting that says where git pushes `branch`, as (key, value), in git's
/// own order: `branch.<name>.pushRemote`, `remote.pushDefault`,
/// `branch.<name>.remote`. `None` when the branch has no remote of its own.
fn configured_push_remote(
    repo: &Path,
    branch: &str,
) -> Result<Option<(String, String)>, CommandError> {
    for key in [
        format!("branch.{branch}.pushRemote"),
        "remote.pushDefault".to_string(),
        format!("branch.{branch}.remote"),
    ] {
        // `.` is this repository itself: a branch that tracks a local one.
        if let Some(named) =
            config_get_exact(repo, &key)?.filter(|named| !named.is_empty() && named != ".")
        {
            return Ok(Some((key, named)));
        }
    }
    Ok(None)
}

/// The configured remote a push of `branch` with no named remote goes to: its
/// own ([`configured_push_remote`]), else the choice an unpublished branch
/// makes. What the checked-out branch is configured for does not decide it.
fn implicit_push_remote(repo: &Path, branch: &str) -> Result<String, CommandError> {
    if let Some((key, named)) = configured_push_remote(repo, branch)? {
        if crate::engine::remotes::list_names(repo)?.contains(&named) {
            return Ok(named);
        }
        return Err(format!(
            "`{key}` is set to `{}`, which is not a remote of this repository. \
             Add that remote or change the setting.",
            crate::ledger::redact::url_for_display(&named).display
        )
        .into());
    }
    unpublished_push_remote(repo)
}

/// Where [`push_destination_argv`] sends `branch`, for a person to agree to.
/// Refused when git's configuration would send it to a branch of another name:
/// the remote and the branch would not say where it goes.
fn branch_push_destination(repo: &Path, branch: &str) -> Result<PushDestination, CommandError> {
    validate_push_branch(branch)?;
    let remote = implicit_push_remote(repo, branch)?;
    validate_agent_ref_name(&remote)?;
    refuse_pushed_elsewhere(repo, &remote, branch)?;
    crate::engine::remotes::push_destination(repo, &remote)
}

/// The push of `branch` to the destination a person agreed to. It is worked out
/// again here, and a different answer is refused rather than pushed. A branch
/// without an upstream gets this one.
fn push_destination_argv(
    repo: &Path,
    branch: &str,
    confirmed: &PushDestination,
) -> Result<Vec<String>, CommandError> {
    let now = branch_push_destination(repo, branch)?;
    if now != *confirmed {
        return Err(format!(
            "Nothing was pushed: `{branch}` now goes to {} ({}), not to {} ({}) as you \
             confirmed. Try again to confirm the new destination.",
            now.remote, now.url, confirmed.remote, confirmed.url
        )
        .into());
    }
    let mut args = vec!["push".to_string()];
    if matches!(
        branch_upstream(repo, branch),
        Ok(BranchUpstream::Unconfigured)
    ) {
        args.push("-u".into());
    }
    args.push(now.remote);
    args.push(branch.to_string());
    Ok(args)
}

/// The fetch that fast-forwards local `branch`, which HEAD is not on, from the
/// upstream its own configuration names. No leading `+`, so git refuses a branch
/// that has diverged; git also refuses one checked out in another worktree.
fn plan_branch_fast_forward(repo: &Path, branch: &str) -> Result<Vec<String>, CommandError> {
    validate_push_branch(branch)?;
    let read = |key: &str| config_get_exact(repo, &format!("branch.{branch}.{key}"));
    let (Some(remote), Some(merge)) = (read("remote")?, read("merge")?) else {
        return Err(format!("`{branch}` has no upstream branch to pull from.").into());
    };
    crate::engine::remotes::require_configured(repo, &remote)?;
    validate_agent_ref_name(&remote)?;
    let Some(upstream) = merge.strip_prefix("refs/heads/") else {
        return Err(format!("The upstream of `{branch}` ({merge}) is not a branch.").into());
    };
    validate_push_branch(upstream)?;
    Ok(vec![
        "fetch".to_string(),
        remote,
        format!("refs/heads/{upstream}:refs/heads/{branch}"),
    ])
}

/// The one validator for a branch, tag, remote or revision name that reaches a
/// git argv: git's own `check-ref-format` rules (rules 1 and 3-10 of
/// `git help check-ref-format`; rule 2 is not enforced, so one-level names such
/// as `main` and `HEAD` pass), reimplemented here so it never spawns git — it
/// runs in loops on read paths.
///
/// There is no shell in the way: every caller hands the name to git as one argv
/// element, so a character git allows (`&`, `(`, `=`, `;`, `$`, `]`, ...) needs
/// no refusal here. Anything that renders a name into text a human might paste
/// into a shell must quote it (see `deadbranch`'s backup file).
///
/// Two rules are stricter than git, on purpose:
/// - a leading `-` is refused on every path, so a name can never be read as an
///   option;
/// - the C1 control code points U+0080-U+009F are refused. Git sees them as
///   ordinary bytes and accepts them, but branch names are rendered into
///   xterm.js terminals, which act on them (U+009B is CSI), so accepting one
///   would be a terminal escape-injection path.
///
/// The tests check this function against `git check-ref-format` over a table and
/// a sweep of short names, and name the C1 rows as the expected divergence.
/// Maximum byte length of a Git ref name (matching `git-ai` `MaxReferenceNameLength`).
pub const MAX_REFERENCE_NAME_LENGTH: usize = 1024;
/// Reserved internal Waylode/GitPulse ref namespace protected from agent branch/ref mutations.
pub const RESERVED_GITPULSE_REF_PREFIX: &str = "refs/gitpulse/";
/// DWIM decoy prefixes that hijack unqualified ref resolution when the real ref is absent.
const DWIM_DECOY_PREFIXES: &[&str] = &[
    "refs/refs/",
    "refs/tags/refs/",
    "refs/heads/refs/",
    "refs/remotes/refs/",
];

pub fn validate_ref_name(name: &str) -> Result<(), CommandError> {
    if name.is_empty() || name.starts_with('-') || name.contains('\0') {
        return Err("Invalid ref name".into());
    }
    if name.len() > MAX_REFERENCE_NAME_LENGTH {
        return Err(format!("Invalid ref name: exceeds {MAX_REFERENCE_NAME_LENGTH} bytes").into());
    }
    if DWIM_DECOY_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return Err("Invalid ref name: DWIM decoy ref prefix is not allowed".into());
    }
    // Rule 3.
    if name.contains("..") {
        return Err("Invalid ref name: contains traversal '..'".into());
    }
    // Rule 6: no leading or trailing '/', no '//' — every component has a body.
    if name.split('/').any(str::is_empty) {
        return Err("Invalid ref name: empty path component".into());
    }
    // Rule 1: a ".lock" suffix on ANY component collides with git's lock files
    // under .git/refs/, and a leading '.' on any component hides it.
    for component in name.split('/') {
        if component.starts_with('.') || component.ends_with(".lock") {
            return Err("Invalid ref name: invalid path component".into());
        }
    }
    // Rule 7.
    if name.ends_with('.') {
        return Err("Invalid ref name: invalid suffix".into());
    }
    // Rules 8 and 9.
    if name == "@" || name.contains("@{") {
        return Err("Invalid ref name: invalid '@' sequence".into());
    }
    // Rules 4, 5 and 10: ASCII control characters (DEL included), space, and
    // `~ ^ : ? * [ \`. A lone `]` is legal; only `[` opens a glob. DEL and the
    // C1 range U+0080-U+009F are refused together (the C1 half is stricter than
    // git; see above).
    if name.chars().any(|c| {
        c < ' '
            || ('\u{7f}'..='\u{9f}').contains(&c)
            || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return Err("Invalid ref name: contains a character git forbids in ref names".into());
    }
    Ok(())
}

/// Validates a ref name for external/agent mutations, additionally protecting
/// `refs/gitpulse/*` internal refs (while [`validate_ref_name`] continues to
/// validate internal `refs/gitpulse/{green,turns}/*` refs) and the two places
/// that hold work nothing else does: `refs/waylode/retired/*` and the
/// snapshots under `refs/waylode/handoffs/*`. The hook's `ref_guard` refuses
/// the same three to an agent's shell.
pub fn validate_agent_ref_name(name: &str) -> Result<(), CommandError> {
    validate_ref_name(name)?;
    for reserved in [
        RESERVED_GITPULSE_REF_PREFIX,
        crate::engine::retired_lane::RETIRED_REF_PREFIX,
        crate::engine::handoff::REF_PREFIX,
    ] {
        if name.starts_with(reserved) || Some(name) == reserved.strip_suffix('/') {
            return Err(format!(
                "Invalid ref name: {reserved}* is reserved for Waylode internal state"
            )
            .into());
        }
    }
    Ok(())
}

/// Validates an unqualified branch/tag name where Git will prepend
/// `refs/heads/` or `refs/tags/`, preventing `refs/heads/refs/...` DWIM decoys.
pub(crate) fn validate_short_ref_name(name: &str) -> Result<(), CommandError> {
    validate_agent_ref_name(name)?;
    if name == "refs"
        || name.starts_with("refs/")
        || name.starts_with("heads/refs/")
        || name.starts_with("tags/refs/")
        || name.starts_with("remotes/refs/")
    {
        return Err("Invalid ref name: DWIM decoy ref prefix is not allowed".into());
    }
    Ok(())
}

pub fn validate_oid(oid: &str) -> Result<(), CommandError> {
    if oid.is_empty() || oid.len() > 64 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid commit id".into());
    }
    Ok(())
}

/// True for a full-length object id: exactly 40 (SHA-1) or 64 (SHA-256) hex
/// digits, the only form that names one commit for good. [`validate_oid`]
/// accepts any 1 to 64 hex digits, abbreviations included; this does not.
pub fn is_full_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validates a single revision argument supplied by the UI.
///
/// Caller audit (all four call sites pass exactly one commit-ish each,
/// sourced from the frontend as OIDs or branch names):
///
/// - `execute_rebase_sequence`: `onto_commit` → `rebase -i`, step
///   `commit_id` → `rev-parse`;
/// - `worktree::add_worktree`: `start_point` → `worktree add … <start>`;
/// - `git_reader::get_file_blob`: still independently rejects `:` (a leftover
///   belt from when it concatenated `<rev>:<path>`). Blob bytes now come from
///   `ls-tree` + `cat-file`, never from a `rev:path` object name.
///
/// No caller ever passes ranges (`a..b`), reflog syntax (`@{u}`, `HEAD@{1}`),
/// or peel suffixes (`^{tree}`), so tightening to forbid them is proven safe:
/// `:` would inject into downstream `rev:path` specs, `{}` enables the
/// reflog/peel/search grammar, and `..` turns a single revision into a range.
pub fn validate_oid_or_revision(rev: &str) -> Result<(), CommandError> {
    if rev.is_empty() || rev.starts_with('-') || rev.contains('\0') {
        return Err("Invalid revision".into());
    }
    if rev.contains("..") {
        return Err("Invalid revision: ranges ('..') are not accepted".into());
    }
    if rev.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                ' ' | ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>' | ':' | '{' | '}'
            )
    }) {
        return Err("Invalid revision".into());
    }
    Ok(())
}

// ── Agent git operation log (`refs/gitpulse/ops/*`) & CAS undo ─────────────────
//
// Security-Impact Statement (`refs/gitpulse/ops/*`):
// - Namespace & authority: snapshots are stored solely under `refs/gitpulse/ops/<n>`
//   by the desktop app process inside `GitWriter` (under `repo_mutation_lock`),
//   never by external hook scripts; `hooks/` stays strictly decide-only and only
//   sends `Request::RecordGitOp` over the UID-authenticated single-instance unix
//   socket mailbox. Failed or unreachable snapshot attempts write an
//   `"unsnapshotted"` ledger row and emit a visible notice rather than failing open
//   in silence.
// - Command & secret handling: command text recorded in snapshot commit metadata is
//   passed through `crate::ledger::redact::text` before writing commit objects so
//   tokens/credentials embedded in shell commands do not persist in git history.
// - Working-tree & ref integrity on Undo: every ref restore runs under
//   `harness::guard` (`cmd_undo_op_snapshot`), checks `repo_op::detect` to refuse
//   parked multi-step states, refuses dirty working trees unless `confirm_dirty` is
//   explicitly set after UI review, and executes atomic `git update-ref --stdin`
//   with explicit expected old OIDs (CAS), refusing and naming any moved ref.
//   Every line is judged before the first one runs (`op_undo`).
// - Config hygiene: snapshot creation uses inline `-c` flags only (`user.name`,
//   `user.email`, `commit.gpgsign=false`) and cap/expiry eviction deletes refs via
//   `git update-ref -d` without ever modifying `.git/config`.

/// Identity flags for objects GitPulse writes on its own behalf (op-log
/// snapshots, turn checkpoints): inline `-c`, never `.git/config`.
pub(crate) const SNAPSHOT_IDENTITY_ARGS: [&str; 6] = [
    "-c",
    "user.name=GitPulse",
    "-c",
    "user.email=gitpulse@local",
    "-c",
    "commit.gpgsign=false",
];

// Not judged exactly as run: Waylode's own records under `refs/gitpulse/` (these
// snapshots, land proposals, turn checkpoints, handoffs, and the backup of a
// branch that has landed) are written without asking the gate, except where a
// caller passes one. No branch, tag or file of the repository is there.

/// Ref prefix under which pre-op agent snapshots are stored.
pub const OP_REF_PREFIX: &str = "refs/gitpulse/ops/";
/// Maximum number of retained snapshots per repository before oldest are evicted.
pub const MAX_OPS: usize = 50;
/// Snapshot retention window in seconds before automatic expiry pruning (7 days).
pub const OP_EXPIRY_SECS: u64 = 7 * 24 * 3600;
const OP_SNAPSHOT_VERSION: u32 = 1;
/// Ids tried for one snapshot before a ref collision is reported as a failure.
const OP_SEQ_ATTEMPTS: usize = 16;
const OP_SNAPSHOT_PARENT_CAP: usize = 64;
const OP_MAX_LIST_LIMIT: usize = 200;

/// One recorded ref in an agent operation snapshot alongside its current live target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpRefEntry {
    pub refname: String,
    pub oid: String,
    pub current_oid: Option<String>,
}

/// Summary of one pre-op snapshot commit stored under `refs/gitpulse/ops/<seq>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpSnapshotSummary {
    pub seq: u64,
    pub op_ref: String,
    pub snapshot_oid: String,
    pub created_at: i64,
    pub command: String,
    pub head_ref: Option<String>,
    pub head_oid: Option<String>,
    pub stash_oid: Option<String>,
    pub refs: Vec<OpRefEntry>,
}

/// Bounded list of agent operation snapshots, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpSnapshotList {
    pub entries: Vec<OpSnapshotSummary>,
    pub total: usize,
    pub truncated: bool,
}

/// Caller's reviewed expectation for a single ref during CAS undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoExpectation {
    pub refname: String,
    pub expected_oid: Option<String>,
}

/// Reviewed plan to restore every ref recorded in snapshot `seq` via CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoPlan {
    pub seq: u64,
    pub expected_refs: Vec<OpUndoExpectation>,
    pub confirm_dirty: bool,
    /// What [`LatestOpSnapshot::changed_since`] listed when the person agreed.
    /// The undo refuses when the list is another one by now. `None` from a
    /// review that shows every ref itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_since: Option<Vec<OpRefSince>>,
}

/// A branch or tag that an undo would change although the operation it undoes
/// did not leave it where it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpRefSince {
    pub refname: String,
    /// `None` when it is gone and the undo would make it again.
    pub current_oid: Option<String>,
    /// `None` when it was made since and the undo would delete it.
    pub restored_oid: Option<String>,
}

/// Result of restoring snapshot `seq` via atomic CAS `update-ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoOutcome {
    pub seq: u64,
    pub op_ref: String,
    pub restored_refs: usize,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// The branches that stay as they are, each with the reason.
    pub kept: Vec<String>,
    /// Sequence number of the pre-undo snapshot recorded immediately before
    /// restoring `seq`, allowing this undo itself to be undone as Redo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_undo_seq: Option<u64>,
}

/// Summary of the latest undoable operation snapshot for global Undo / Redo UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestOpSnapshot {
    pub seq: u64,
    pub op_ref: String,
    pub created_at: i64,
    pub command: String,
    pub label: String,
    pub is_redo: bool,
    pub head_ref: Option<String>,
    pub head_oid: Option<String>,
    pub has_stash: bool,
    pub expected_refs: Vec<OpUndoExpectation>,
    /// The refs an undo would change besides what the operation itself did.
    pub changed_since: Vec<OpRefSince>,
    /// Whether it is on record where the operation left the refs. When not,
    /// as for an agent's command, `changed_since` has its own changes too.
    pub result_known: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpSnapshotRefRecord {
    refname: String,
    oid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpSnapshotPayload {
    v: u32,
    seq: u64,
    created_at: i64,
    command: String,
    head_ref: Option<String>,
    head_oid: Option<String>,
    stash_oid: Option<String>,
    refs: Vec<OpSnapshotRefRecord>,
    /// The operation that was under way in the checkout (a merge that the
    /// snapshotted commit concludes, say). Its state is not in the snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parked: Option<String>,
    /// The refs that were not as in `refs` once the operation was done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left: Option<Vec<OpRefLeft>>,
}

/// Where an operation left a ref it changed: `None` when it deleted it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpRefLeft {
    refname: String,
    oid: Option<String>,
}

#[derive(Debug, Clone)]
struct LiveRefRow {
    refname: String,
    oid: String,
    commit_oid: Option<String>,
}

pub(crate) fn absent_oid_for_len(oid_len: usize) -> &'static str {
    if oid_len == 64 {
        "0000000000000000000000000000000000000000000000000000000000000000"
    } else {
        "0000000000000000000000000000000000000000"
    }
}

fn repo_absent_oid(
    repo: &Path,
    head_oid: Option<&str>,
    refs: &[LiveRefRow],
) -> Result<&'static str, CommandError> {
    if let Some(oid) = head_oid.or_else(|| refs.first().map(|r| r.oid.as_str())) {
        return Ok(absent_oid_for_len(oid.len()));
    }
    let fmt = git_text(repo, &["rev-parse", "--show-object-format"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    Ok(absent_oid_for_len(if fmt == "sha256" { 64 } else { 40 }))
}

fn read_head_oid(repo: &Path) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["rev-parse", "--verify", "-q", "HEAD"])?;
    if !run.success {
        return Ok(None);
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.is_empty() {
        return Ok(None);
    }
    validate_oid(&oid)?;
    Ok(Some(oid))
}

fn read_head_symbolic_ref(repo: &Path) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["symbolic-ref", "-q", "HEAD"])?;
    if !run.success {
        return Ok(None);
    }
    let name = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if name.is_empty() {
        Ok(None)
    } else {
        Ok(Some(name))
    }
}

fn read_heads_and_tags(repo: &Path) -> Result<Vec<LiveRefRow>, CommandError> {
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)",
            "refs/heads",
            "refs/tags",
        ],
    )?;
    let mut rows = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\0').collect();
        if parts.len() < 3 {
            return Err("Unexpected for-each-ref record while reading refs".into());
        }
        let refname = parts[0];
        let oid = parts[1];
        let obj_type = parts[2];
        let peeled_oid = parts.get(3).copied().unwrap_or("");
        let peeled_type = parts.get(4).copied().unwrap_or("");
        validate_ref_name(refname)?;
        validate_oid(oid)?;
        let commit_oid = if obj_type == "commit" {
            Some(oid.to_string())
        } else if obj_type == "tag" && peeled_type == "commit" && is_full_oid(peeled_oid) {
            Some(peeled_oid.to_string())
        } else {
            None
        };
        rows.push(LiveRefRow {
            refname: refname.to_string(),
            oid: oid.to_string(),
            commit_oid,
        });
    }
    Ok(rows)
}

/// Returns `true` when the working tree or index holds user changes that an
/// op-log undo could overwrite. Ignores only untracked `.devcouncil/` entries
/// created by GitPulse's own SQLite ledger/workbench state in repositories
/// whose `.gitignore` does not yet cover `.devcouncil/`.
fn working_tree_has_user_changes(repo: &Path) -> Result<bool, CommandError> {
    let raw = git_text(repo, &["status", "--porcelain=v1", "-z"])?;
    for entry in raw.split('\0') {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let path = &entry[3..];
        if status == "??" && (path == ".devcouncil" || path.starts_with(".devcouncil/")) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

fn list_op_ref_tips(repo: &Path) -> Result<Vec<(u64, String, String)>, CommandError> {
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            OP_REF_PREFIX,
        ],
    )?;
    let mut tips = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((refname, oid)) = line.split_once('\0') else {
            continue;
        };
        let Some(suffix) = refname.strip_prefix(OP_REF_PREFIX) else {
            continue;
        };
        let Ok(seq) = suffix.parse::<u64>() else {
            continue;
        };
        if validate_oid(oid).is_err() {
            continue;
        }
        tips.push((seq, refname.to_string(), oid.to_string()));
    }
    tips.sort_by_key(|(seq, _, _)| *seq);
    Ok(tips)
}

fn read_op_payload(
    repo: &Path,
    seq: u64,
    op_ref: &str,
    snapshot_oid: &str,
) -> Result<OpSnapshotPayload, CommandError> {
    let raw = git_text(repo, &["cat-file", "commit", snapshot_oid])?;
    parse_op_payload(&raw, seq, op_ref, snapshot_oid)
}

fn parse_op_payload(
    raw: &str,
    seq: u64,
    op_ref: &str,
    snapshot_oid: &str,
) -> Result<OpSnapshotPayload, CommandError> {
    let (_, body) = raw
        .split_once("\n\n")
        .ok_or_else(|| format!("Snapshot {op_ref} ({snapshot_oid}) has no commit message body"))?;
    let trimmed = body.trim();
    let payload: OpSnapshotPayload = serde_json::from_str(trimmed)
        .map_err(|e| format!("Snapshot {op_ref} ({snapshot_oid}) payload is invalid JSON: {e}"))?;
    if payload.seq != seq {
        return Err(format!(
            "Snapshot {op_ref} sequence mismatch: payload carries {}, ref carries {seq}",
            payload.seq
        )
        .into());
    }
    Ok(payload)
}

/// The payloads of `tips` by ref name, read in one process. A snapshot whose
/// payload cannot be read is left out, which is never a reason to delete it.
fn read_op_payloads(
    repo: &Path,
    tips: &[(u64, String, String)],
) -> HashMap<String, OpSnapshotPayload> {
    const SNAPSHOT_COMMIT: BatchObject = BatchObject {
        kind: "commit",
        noun: "op snapshot",
    };
    let oids: Vec<String> = tips.iter().map(|(_, _, oid)| oid.clone()).collect();
    let commits = read_objects_batch(
        repo,
        &oids,
        SNAPSHOT_COMMIT,
        MAX_OUTPUT_BYTES,
        &|bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned(),
    );
    tips.iter()
        .filter_map(|(seq, op_ref, oid)| {
            let payload = match commits.get(oid) {
                Some(Ok(raw)) => parse_op_payload(raw, *seq, op_ref, oid),
                // Every payload lists all refs, so many together can pass the
                // output limit that each one alone stays under.
                _ => read_op_payload(repo, *seq, op_ref, oid),
            };
            Some((op_ref.clone(), payload.ok()?))
        })
        .collect()
}

/// Writes the commit that holds `payload`, which no ref names yet.
fn write_snapshot_commit(
    repo: &Path,
    tree_oid: &str,
    parents: &[String],
    payload: &OpSnapshotPayload,
) -> Result<String, CommandError> {
    let payload_bytes = serde_json::to_vec(payload)
        .map_err(|e| format!("Failed to serialize op snapshot payload: {e}"))?;
    let mut args: Vec<&str> = SNAPSHOT_IDENTITY_ARGS.to_vec();
    args.extend(["commit-tree", tree_oid]);
    for parent in parents {
        args.extend(["-p", parent.as_str()]);
    }
    args.extend(["-F", "-"]);
    let commit_run = git_captured_with_stdin(repo, &args, &payload_bytes)?;
    if !commit_run.success {
        return Err(format!(
            "Failed to write op snapshot commit object: {}",
            String::from_utf8_lossy(&commit_run.stderr).trim()
        )
        .into());
    }
    let snapshot_oid = String::from_utf8_lossy(&commit_run.stdout)
        .trim()
        .to_string();
    validate_oid(&snapshot_oid)?;
    Ok(snapshot_oid)
}

fn resolve_snapshot_tree_oid(repo: &Path, head_oid: Option<&str>) -> Result<String, CommandError> {
    if head_oid.is_some() {
        let tree = git_text(repo, &["rev-parse", "--verify", "HEAD^{tree}"])?;
        let trimmed = tree.trim();
        validate_oid(trimmed)?;
        return Ok(trimmed.to_string());
    }
    let out = git_with_stdin(repo, &["mktree"], b"")?;
    let tree = String::from_utf8_lossy(&out).trim().to_string();
    validate_oid(&tree)?;
    Ok(tree)
}

fn prune_op_snapshots_locked(
    repo: &Path,
    now_secs: i64,
    max_ops: usize,
    expiry_secs: u64,
    keep_seq: Option<u64>,
) -> Result<usize, CommandError> {
    // What a restack can still be undone with stays, whatever else was recorded since,
    // and does not count: there are never more of these than restacks on record.
    let needed = crate::engine::post_land_restack::needed_snapshots(repo)?;
    let mut tips = list_op_ref_tips(repo)?;
    tips.retain(|(_, op_ref, _)| !needed.contains(op_ref));
    let payloads = read_op_payloads(repo, &tips);
    let mut survivors: Vec<(u64, String, String)> = Vec::new();
    let mut removed = 0usize;

    for (seq, op_ref, snapshot_oid) in tips {
        let is_kept = keep_seq == Some(seq) && max_ops > 0;
        let expired = if is_kept {
            false
        } else {
            // Only a payload that was read can say that it is old.
            payloads.get(&op_ref).is_some_and(|payload| {
                now_secs > payload.created_at
                    && (now_secs - payload.created_at) as u64 > expiry_secs
            })
        };
        if expired {
            let run = git_captured(repo, &["update-ref", "-d", &op_ref, &snapshot_oid])?;
            if !run.success {
                return Err(format!(
                    "Failed to prune expired snapshot {op_ref}: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                )
                .into());
            }
            removed += 1;
        } else {
            survivors.push((seq, op_ref, snapshot_oid));
        }
    }

    if survivors.len() > max_ops {
        let mut excess = survivors.len() - max_ops;
        for (seq, op_ref, snapshot_oid) in survivors {
            if excess == 0 {
                break;
            }
            if keep_seq == Some(seq) && max_ops > 0 {
                continue;
            }
            let run = git_captured(repo, &["update-ref", "-d", &op_ref, &snapshot_oid])?;
            if !run.success {
                return Err(format!(
                    "Failed to evict oldest snapshot {op_ref}: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                )
                .into());
            }
            removed += 1;
            excess -= 1;
        }
    }

    Ok(removed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplayRefUpdate {
    refname: String,
    short_name: String,
    new_oid: String,
    old_oid: String,
}

/// What replaying one branch came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BranchReplay {
    NewTip(String),
    Conflict,
}

#[derive(PartialEq, Eq)]
struct RestackHolder {
    path: PathBuf,
    is_prunable: bool,
}

/// The checkouts that have each of `branches`, in that order. The inner `Err`
/// says which one a rebase or bisect has taken over, wherever that runs: Git
/// lists its worktree as detached.
fn restack_holders<'a>(
    repo: &Path,
    branches: impl Iterator<Item = &'a str>,
) -> Result<Result<Vec<Vec<RestackHolder>>, String>, CommandError> {
    let busy = crate::engine::restack_facts::branches_in_an_operation(repo)?;
    let entries = crate::engine::worktree::read_worktree_entries(repo)?;
    let mut holders = Vec::new();
    for branch in branches {
        if let Some(why) = busy.get(branch) {
            return Ok(Err(format!("'{branch}': {why}")));
        }
        let of_branch = entries
            .iter()
            .filter(|entry| entry.branch.as_deref() == Some(branch))
            .map(|entry| RestackHolder {
                path: PathBuf::from(&entry.path),
                is_prunable: entry.is_prunable,
            });
        holders.push(of_branch.collect());
    }
    Ok(Ok(holders))
}

#[cfg(test)]
thread_local! {
    /// Stops the next [`AllowedMoves::run`] of this thread as a crash would, after
    /// the refs moved and before a checkout follows.
    pub(crate) static CRASH_AFTER_REFS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct BranchMovePlan {
    update: ReplayRefUpdate,
    old_tree: String,
    new_tree: String,
    holders: Vec<RestackHolder>,
    pre_digests: Vec<[u8; 32]>,
    /// Brings a checkout from the old tree to the new one, and back.
    advance: HostCommand,
    put_back: HostCommand,
}

/// Branches about to move, with every command that will be used for it. A gate is
/// asked in [`Self::judged`], and only what comes back from it can run them.
pub(crate) struct BranchMoves {
    update_refs: HostCommand,
    refresh_index: HostCommand,
    plans: Vec<BranchMovePlan>,
    /// No checkout follows, because it already shows what the ref goes back to.
    refs_only: bool,
}

/// One checkout that follows its branch, allowed there and back.
struct CheckoutMove<'a> {
    plan: &'a BranchMovePlan,
    path: &'a Path,
    pre_digest: [u8; 32],
    ahead: Move<'a>,
    behind: Move<'a>,
}

/// [`BranchMoves`] that a gate has allowed, each command for the folder it runs in.
/// The way back is among them: once a branch has moved, nothing is asked any more.
#[must_use]
pub(crate) struct AllowedMoves<'a> {
    moves: &'a BranchMoves,
    repo: &'a Path,
    update_refs: Allowed<'a>,
    /// The checkouts that follow, and what puts the refs back when one cannot.
    following: Option<(Allowed<'a>, Vec<CheckoutMove<'a>>)>,
}

impl BranchMoves {
    /// Asks `gate` about every command, the ones that put things back after a
    /// failure included. The refs move in `repo_canon`, the files in each checkout.
    pub(crate) fn judged<'a>(
        &'a self,
        repo_canon: &'a Path,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<AllowedMoves<'a>, CommandError> {
        let update_refs = self.update_refs.args().judged_in(repo_canon, gate)?;
        let follows = self.plans.iter().any(|plan| !plan.holders.is_empty());
        let refs_back = follows
            .then(|| self.update_refs.args().judged_in(repo_canon, gate))
            .transpose()?;
        let refresh = &self.refresh_index;
        let mut checkouts = Vec::new();
        for plan in &self.plans {
            for (holder, &pre_digest) in plan.holders.iter().zip(&plan.pre_digests) {
                let path = &holder.path;
                checkouts.push(CheckoutMove {
                    plan,
                    path,
                    pre_digest,
                    ahead: Move::judged(path, refresh, &plan.advance, gate)?,
                    behind: Move::judged(path, refresh, &plan.put_back, gate)?,
                });
            }
        }
        Ok(AllowedMoves {
            moves: self,
            repo: repo_canon,
            update_refs,
            following: refs_back.map(|back| (back, checkouts)),
        })
    }

    /// Before any ref moves: whether everything is still as it was planned.
    fn require_as_planned(&self, repo_canon: &Path) -> Result<(), CommandError> {
        // Asked when the move was planned, and again now: a gate was asked in
        // between, which takes time, and `read-tree -u` overwrites an ignored file
        // that has appeared in the place of an incoming one. The list of checkouts
        // is read again too: one that was added since would be left behind.
        let names = self
            .plans
            .iter()
            .map(|plan| plan.update.short_name.as_str());
        let now = restack_holders(repo_canon, names)??;
        let moved = self
            .plans
            .iter()
            .zip(&now)
            .find(|(plan, now)| !self.refs_only && plan.holders != **now);
        if let Some((plan, _)) = moved {
            return Err(format!(
                "'{}' was checked out or released somewhere meanwhile. Try again",
                plan.update.short_name
            )
            .into());
        }
        for plan in &self.plans {
            refuse_unsafe_restack_holders(
                repo_canon,
                &plan.update.short_name,
                &plan.old_tree,
                &plan.new_tree,
                &plan.holders,
            )?;
        }
        Ok(())
    }
}

impl AllowedMoves<'_> {
    /// Moves the branches, all or none. An error is a ref that moved meanwhile, or
    /// a checkout that could not follow, after which everything was put back as
    /// far as the message says.
    pub(crate) fn run(self) -> Result<(), CommandError> {
        let Self {
            moves,
            repo,
            update_refs,
            following,
        } = self;
        moves.require_as_planned(repo)?;
        let mut stdin = String::new();
        for plan in &moves.plans {
            stdin.push_str(&format!(
                "update {} {} {}\n",
                plan.update.refname, plan.update.new_oid, plan.update.old_oid
            ));
        }
        let ref_tx = update_refs
            .run(|dir, args| git_captured_with_stdin(dir, args, stdin.as_bytes()))?
            .require_complete("git update-ref --stdin")?;
        if !ref_tx.success {
            let stderr = String::from_utf8_lossy(&ref_tx.stderr).trim().to_string();
            return Err(format!(
                "Atomic ref update failed for [{}]: {}",
                moves
                    .plans
                    .iter()
                    .map(|plan| plan.update.short_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                summarize_git_failure(&stderr)
            )
            .into());
        }

        #[cfg(test)]
        if CRASH_AFTER_REFS.take() {
            panic!("a crash between the refs and the checkout");
        }

        let Some((refs_back, checkouts)) = following else {
            return Ok(());
        };
        let mut advanced = Vec::with_capacity(checkouts.len());
        for checkout in checkouts {
            let CheckoutMove {
                plan,
                path,
                pre_digest,
                ahead,
                behind,
            } = checkout;
            if let Err(err) = ahead.run() {
                let failed = (plan, path, pre_digest);
                return Err(moves
                    .put_everything_back(repo, refs_back, failed, advanced, &err)
                    .into());
            }
            advanced.push((plan, path, pre_digest, behind));
        }
        Ok(())
    }
}

impl BranchMoves {
    /// Undoes a half-done [`AllowedMoves::run`] and says what came of it.
    fn put_everything_back(
        &self,
        repo: &Path,
        refs_back: Allowed<'_>,
        (failed_plan, failed_path, failed_pre_digest): (&BranchMovePlan, &Path, [u8; 32]),
        advanced: Vec<(&BranchMovePlan, &Path, [u8; 32], Move<'_>)>,
        why: &CommandError,
    ) -> String {
        let mut unresolved = Vec::new();
        for (plan, holder_path, pre_digest, behind) in advanced.into_iter().rev() {
            match behind.run() {
                Err(error) => {
                    unresolved.push(format!(
                        "{} could not be moved back ({})",
                        holder_path.display(),
                        error.message()
                    ));
                }
                Ok(()) => match restack_cached_index_digest(holder_path, &plan.old_tree) {
                    Ok(digest) if digest == pre_digest => {}
                    Ok(_) => unresolved.push(format!(
                        "the staged index of {} changed during rollback",
                        holder_path.display()
                    )),
                    Err(error) => unresolved.push(format!(
                        "the staged index of {} could not be verified ({})",
                        holder_path.display(),
                        error.message()
                    )),
                },
            }
        }

        let mut revert_stdin = String::new();
        for plan in &self.plans {
            revert_stdin.push_str(&format!(
                "update {} {} {}\n",
                plan.update.refname, plan.update.old_oid, plan.update.new_oid
            ));
        }
        match refs_back.run(|dir, args| git_captured_with_stdin(dir, args, revert_stdin.as_bytes()))
        {
            Ok(run) if run.success => {}
            Ok(run) => unresolved.push(format!(
                "refs could not be rolled back ({})",
                String::from_utf8_lossy(&run.stderr).trim()
            )),
            Err(error) => unresolved.push(format!(
                "refs could not be rolled back ({})",
                error.message()
            )),
        }

        match restack_cached_index_digest(failed_path, &failed_plan.old_tree) {
            Ok(digest) if digest == failed_pre_digest => {}
            Ok(_) => unresolved.push(format!(
                "the staged index of {} no longer matches its pre-restack state",
                failed_path.display()
            )),
            Err(error) => unresolved.push(format!(
                "the staged index of {} could not be verified ({})",
                failed_path.display(),
                error.message()
            )),
        }

        unresolved.extend(files_left_behind(repo, failed_plan, failed_path));

        if unresolved.is_empty() {
            format!(
            "Checkout {} could not be advanced after restack ({}), so all refs were rolled back.",
            failed_path.display(),
            why.message()
        )
        } else {
            format!(
            "Checkout {} could not be advanced after restack ({}), and rollback was incomplete: {}.",
            failed_path.display(),
            why.message(),
            unresolved.join("; ")
        )
        }
    }
}

/// `git read-tree` writes files before it writes the index, so one that failed
/// half-way leaves some of the new version behind. They are named, not removed:
/// that is only known to be safe for whoever knows the files.
fn files_left_behind(repo: &Path, plan: &BranchMovePlan, checkout: &Path) -> Option<String> {
    let at = checkout.display();
    match changed_among_incoming(repo, &plan.old_tree, &plan.new_tree, checkout) {
        Ok(None) => None,
        Ok(Some(named)) => Some(format!(
            "files of the new version are still in {at}: {named}"
        )),
        Err(why) => Some(format!(
            "whether files of the new version are left in {at} could not be checked ({why})"
        )),
    }
}

/// The files that going from `old_tree` to `new_tree` writes and that are not as the
/// index of `checkout` has them.
fn changed_among_incoming(
    repo: &Path,
    old_tree: &str,
    new_tree: &str,
    checkout: &Path,
) -> Result<Option<String>, String> {
    const NAMED: usize = 10;
    let (incoming, _) = restack_incoming_changes(repo, old_tree, new_tree)?;
    let changed = match crate::engine::worktree::user_changed_paths(&checkout.to_string_lossy()) {
        Ok((changed, false)) => changed,
        Ok((_, true)) => return Err("too many files changed".to_string()),
        Err(error) => return Err(error.message().to_string()),
    };
    // One that is ignored is not among the changed ones.
    let left: Vec<&str> = incoming
        .iter()
        .filter(|entry| {
            changed.contains(&entry.path)
                || (entry.old_mode == "000000"
                    && std::fs::symlink_metadata(checkout.join(&entry.path)).is_ok())
        })
        .map(|entry| entry.path.as_str())
        .collect();
    if left.is_empty() {
        return Ok(None);
    }
    let named = left.iter().take(NAMED).copied().collect::<Vec<_>>();
    let more = match left.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Ok(Some(format!("{}{more}", named.join(", "))))
}

struct RestackIncomingEntry {
    old_mode: String,
    new_mode: String,
    path: String,
}

fn parse_replay_updates(stdout: &[u8]) -> Result<Vec<ReplayRefUpdate>, CommandError> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| CommandError::from("git replay output was not valid UTF-8"))?;
    let mut updates = Vec::new();
    let mut seen_refs = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        if parts.len() != 4 || parts[0] != "update" {
            return Err(format!("Unexpected git replay output line '{trimmed}'").into());
        }
        let refname = parts[1];
        let Some(short_name) = refname.strip_prefix("refs/heads/") else {
            return Err(format!("Unexpected non-branch ref '{refname}' in git replay").into());
        };
        validate_short_ref_name(short_name)?;
        let new_oid = parts[2];
        let old_oid = parts[3];
        if !is_full_oid(new_oid) || !is_full_oid(old_oid) {
            return Err(format!("Invalid OID in git replay output line '{trimmed}'").into());
        }
        if !seen_refs.insert(refname.to_string()) {
            return Err(format!("Duplicate ref '{refname}' in git replay output").into());
        }
        updates.push(ReplayRefUpdate {
            refname: refname.to_string(),
            short_name: short_name.to_string(),
            new_oid: new_oid.to_string(),
            old_oid: old_oid.to_string(),
        });
    }
    Ok(updates)
}

fn restack_tree_of(repo: &Path, oid: &str) -> Result<String, CommandError> {
    let spec = format!("{oid}^{{tree}}");
    let text = git_text(repo, &["rev-parse", "--verify", spec.as_str()])?;
    let tree = text.trim();
    if !is_full_oid(tree) {
        return Err(format!("{oid} has no valid tree object ({tree})").into());
    }
    Ok(tree.to_string())
}

fn restack_incoming_changes(
    repo: &Path,
    old_tree: &str,
    new_tree: &str,
) -> Result<(Vec<RestackIncomingEntry>, bool), String> {
    let run = git_captured(
        repo,
        &["diff-tree", "-r", "--raw", "-z", old_tree, new_tree],
    )
    .and_then(|r| r.require_complete("git diff-tree"))
    .map_err(|e| e.into_message())?;
    if !run.success {
        return Err(format!(
            "Could not inspect incoming tree diff: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    let bytes = &run.stdout;
    let mut entries = Vec::new();
    let mut touches_gitlink = false;
    let mut i = 0;
    while i < bytes.len() {
        let Some(meta_rel_end) = bytes[i..].iter().position(|&b| b == 0) else {
            return Err("git diff-tree returned truncated metadata".to_string());
        };
        let meta = std::str::from_utf8(&bytes[i..i + meta_rel_end])
            .map_err(|_| "git diff-tree returned non-UTF-8 metadata".to_string())?;
        i += meta_rel_end + 1;
        let Some(rest) = meta.strip_prefix(':') else {
            return Err(format!("Unexpected git diff-tree record '{meta}'"));
        };
        let parts: Vec<&str> = rest.split_ascii_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!("Unexpected git diff-tree raw fields in '{meta}'"));
        }
        let (old_mode, new_mode, status) = (parts[0], parts[1], parts[4]);
        if !matches!(status, "A" | "M" | "D" | "T") {
            return Err(format!("Unexpected git diff-tree status '{status}'"));
        }
        let Some(path_rel_end) = bytes[i..].iter().position(|&b| b == 0) else {
            return Err("git diff-tree returned truncated path".to_string());
        };
        let path = std::str::from_utf8(&bytes[i..i + path_rel_end])
            .map_err(|_| "Incoming restack change has a non-UTF-8 path".to_string())?;
        i += path_rel_end + 1;
        if path.is_empty()
            || path.starts_with('/')
            || path.ends_with('/')
            || path
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return Err(format!("Incoming restack path '{path}' is unsafe"));
        }
        if old_mode == "160000" || new_mode == "160000" {
            touches_gitlink = true;
        }
        entries.push(RestackIncomingEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            path: path.to_string(),
        });
    }
    Ok((entries, touches_gitlink))
}

fn restack_holder_ignores_case(holder: &Path) -> Result<bool, String> {
    let platform_ci = cfg!(any(target_os = "macos", target_os = "windows"));
    let run = git_captured(holder, &["config", "--bool", "--get", "core.ignorecase"])
        .map_err(|e| format!("could not read core.ignorecase ({})", e.message()))?;
    match run.status_code {
        0 => Ok(platform_ci
            || String::from_utf8_lossy(&run.stdout)
                .trim()
                .eq_ignore_ascii_case("true")),
        1 => Ok(platform_ci),
        code => Err(format!(
            "could not read core.ignorecase (git exit {code}: {})",
            String::from_utf8_lossy(&run.stderr).trim()
        )),
    }
}

fn restack_normalize_rel_path(raw: &str, ignore_case: bool) -> Option<String> {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    if ignore_case {
        Some(trimmed.to_ascii_lowercase())
    } else {
        Some(trimmed.to_string())
    }
}

fn restack_paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || (a.len() > b.len() && a.as_bytes()[b.len()] == b'/' && a.starts_with(b))
        || (b.len() > a.len() && b.as_bytes()[a.len()] == b'/' && b.starts_with(a))
}

fn restack_has_symlink_ancestor(root: &Path, rel_path: &str) -> Result<bool, std::io::Error> {
    let mut parts = rel_path.split('/').peekable();
    let mut cur = root.to_path_buf();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

fn refuse_unsafe_restack_holders(
    repo: &Path,
    branch: &str,
    old_tree: &str,
    new_tree: &str,
    holders: &[RestackHolder],
) -> Result<(), String> {
    if holders.is_empty() {
        return Ok(());
    }
    let (incoming, touches_gitlink) = restack_incoming_changes(repo, old_tree, new_tree)?;

    for holder in holders {
        let shown = holder.path.display().to_string();
        if holder.is_prunable || !holder.path.is_dir() {
            return Err(format!(
                "checkout '{shown}' holding '{branch}' is missing or prunable"
            ));
        }
        let git_dir = resolve_git_dir(&holder.path)
            .map_err(|e| format!("checkout '{shown}' could not be checked ({})", e.message()))?;
        match std::fs::symlink_metadata(git_dir.join("index.lock")) {
            Ok(_) => {
                return Err(format!(
                    "checkout '{shown}' holding '{branch}' has index.lock held"
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "checkout '{shown}' could not check index.lock ({err})"
                ));
            }
        }
        match crate::engine::repo_op::detect_kind(&holder.path) {
            Ok(None) => {}
            Ok(Some(kind)) => {
                return Err(format!(
                    "checkout '{shown}' holding '{branch}' has a {} in progress",
                    kind.label()
                ));
            }
            Err(err) => {
                return Err(format!(
                    "checkout '{shown}' could not check parked operations ({})",
                    err.message()
                ));
            }
        }
        match crate::engine::repo_op::conflicted_paths(&holder.path) {
            Ok((_, 0)) => {}
            Ok((_, total)) => {
                return Err(format!(
                    "checkout '{shown}' holding '{branch}' has {total} unmerged file(s)"
                ));
            }
            Err(err) => {
                return Err(format!(
                    "checkout '{shown}' could not check unmerged files ({})",
                    err.message()
                ));
            }
        }

        let holder_str = holder
            .path
            .to_str()
            .ok_or_else(|| format!("checkout '{shown}' path is not UTF-8"))?;
        let (dirty_paths, truncated) = crate::engine::worktree::user_changed_paths(holder_str)
            .map_err(|e| format!("checkout '{shown}' dirty check failed: {}", e.message()))?;
        if truncated {
            return Err(format!(
                "checkout '{shown}' holding '{branch}' has too many uncommitted files to verify disjointness"
            ));
        }

        if !dirty_paths.is_empty() {
            if touches_gitlink {
                return Err(format!(
                    "checkout '{shown}' holding '{branch}' has uncommitted files and restack updates a submodule"
                ));
            }
            let ignore_case = restack_holder_ignores_case(&holder.path)?;
            if ignore_case
                && (dirty_paths.iter().any(|p| !p.is_ascii())
                    || incoming.iter().any(|e| !e.path.is_ascii()))
            {
                return Err(format!(
                    "checkout '{shown}' holding '{branch}' has uncommitted non-ASCII paths on case-insensitive fs"
                ));
            }
            let mut norm_incoming = Vec::with_capacity(incoming.len());
            for entry in &incoming {
                let norm =
                    restack_normalize_rel_path(&entry.path, ignore_case).ok_or_else(|| {
                        format!("incoming path '{}' cannot be normalized", entry.path)
                    })?;
                norm_incoming.push(norm);
            }
            for raw_dirty in &dirty_paths {
                let norm_dirty = restack_normalize_rel_path(raw_dirty, ignore_case)
                    .ok_or_else(|| format!("uncommitted path '{raw_dirty}' is unsafe"))?;
                if let Some(clash) = norm_incoming
                    .iter()
                    .find(|inc| restack_paths_overlap(inc, &norm_dirty))
                {
                    return Err(format!(
                        "checkout '{shown}' holding '{branch}' has uncommitted '{raw_dirty}' overlapping '{clash}'"
                    ));
                }
            }
        }

        for entry in &incoming {
            let is_added = entry.old_mode == "000000";
            let is_type_change = !is_added
                && entry.new_mode != "000000"
                && entry.old_mode.get(..3) != entry.new_mode.get(..3);
            if !is_added && !(is_type_change && !dirty_paths.is_empty()) {
                continue;
            }
            match restack_has_symlink_ancestor(&holder.path, &entry.path) {
                Ok(false) => {}
                Ok(true) => {
                    return Err(format!(
                        "checkout '{shown}' has a symlinked parent for incoming '{}'",
                        entry.path
                    ));
                }
                Err(err) => {
                    return Err(format!(
                        "checkout '{shown}' could not inspect parent of '{}' ({err})",
                        entry.path
                    ));
                }
            }
            match std::fs::symlink_metadata(holder.path.join(&entry.path)) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(format!(
                        "checkout '{shown}' already has '{}' on disk",
                        entry.path
                    ));
                }
                Err(err) => {
                    return Err(format!(
                        "checkout '{shown}' could not verify '{}' is absent ({err})",
                        entry.path
                    ));
                }
            }
        }
    }
    Ok(())
}

fn restack_cached_index_digest(path: &Path, old_tree: &str) -> Result<[u8; 32], CommandError> {
    let run = git_captured(path, &["diff-index", "--cached", "--raw", "-z", old_tree])?
        .require_complete("git diff-index")?;
    if !run.success {
        return Err(CommandError::plain(format!(
            "git diff-index --cached --raw -z {old_tree} exited {}: {}",
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    Ok(Sha256::digest(&run.stdout).into())
}

#[cfg(test)]
fn op_snapshot_test_failures() -> &'static Mutex<Vec<(PathBuf, String)>> {
    static FAILURES: OnceLock<Mutex<Vec<(PathBuf, String)>>> = OnceLock::new();
    FAILURES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Op refs another process "creates" right after a snapshot listed the existing
/// ones, so the id it picked is taken by the time it writes its ref.
#[cfg(test)]
fn op_snapshot_test_races() -> &'static Mutex<Vec<(PathBuf, u64)>> {
    static RACES: OnceLock<Mutex<Vec<(PathBuf, u64)>>> = OnceLock::new();
    RACES.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(test)]
fn plant_racing_op_refs(repo: &Path, oid: &str) {
    let seqs: Vec<u64> = {
        let mut guard = op_snapshot_test_races()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut taken = Vec::new();
        guard.retain(|(p, seq)| {
            let mine = p == repo;
            if mine {
                taken.push(*seq);
            }
            !mine
        });
        taken
    };
    for seq in seqs {
        let name = format!("{OP_REF_PREFIX}{seq}");
        git_captured(repo, &["update-ref", &name, oid]).expect("plant racing op ref");
    }
}

// Its only caller is a macOS-only hook test (`desktop::instance` is macOS only).
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn inject_next_op_snapshot_failure_for_test(repo_path: &str, reason: &str) {
    let canon = std::fs::canonicalize(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
    op_snapshot_test_failures()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((canon, reason.to_string()));
}

#[cfg(test)]
fn take_injected_op_snapshot_failure(repo: &Path) -> Option<String> {
    let mut guard = op_snapshot_test_failures()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pos = guard.iter().position(|(p, _)| p == repo)?;
    Some(guard.remove(pos).1)
}

/// The moment an op snapshot's asker stops waiting, read from a clock that a
/// test can script. The asker lets its git write run at that moment, so state
/// captured at or after it may already include the write.
#[derive(Clone, Copy)]
pub(crate) struct AskerDeadline {
    expires_at: Instant,
    now: fn() -> Instant,
}

impl AskerDeadline {
    /// `budget` from `start`, on the real clock.
    pub(crate) fn new(start: Instant, budget: Duration) -> Self {
        Self {
            expires_at: start + budget,
            now: Instant::now,
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn with_clock(expires_at: Instant, now: fn() -> Instant) -> Self {
        Self { expires_at, now }
    }

    /// The instant itself counts as passed: the asker's read deadline fires at
    /// exactly the budget, so an answer at that instant is already unwanted.
    fn has_passed(&self) -> bool {
        (self.now)() >= self.expires_at
    }
}

/// What an op snapshot's asker told the app: the request's id, which ties every
/// ledger row for one write together, and the deadline it will stop waiting at.
#[derive(Clone, Copy, Default)]
pub(crate) struct OpAsk<'a> {
    /// A stash commit the asker already made of the state being snapshotted,
    /// to keep in place of the tracked changes alone.
    pub(crate) stash: Option<&'a str>,
    pub(crate) request_id: Option<&'a str>,
    pub(crate) deadline: Option<AskerDeadline>,
}

/// The failure an app answers when the asker's deadline passed before the state
/// to snapshot was captured. No ref and no snapshotted row exist for it.
pub(crate) const OP_DEADLINE_PASSED: &str =
    "the asker's op-snapshot deadline passed before the repository state was captured; no snapshot was recorded";

impl GitWriter {
    /// Records an app-side pre-operation snapshot under `refs/gitpulse/ops/<n>`
    /// using default retention ([`MAX_OPS`], [`OP_EXPIRY_SECS`]).
    pub(crate) fn record_op_snapshot(
        repo_path: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        ask: &OpAsk<'_>,
    ) -> Result<OpSnapshotSummary, CommandError> {
        Self::record_op_snapshot_with_limits_asked(
            repo_path,
            command,
            session_id,
            task_id,
            crate::ledger::ids::now_millis(),
            MAX_OPS,
            OP_EXPIRY_SECS,
            ask,
        )
    }

    /// [`Self::record_op_snapshot`] with explicit timestamp and retention limits,
    /// for a caller with no asker waiting on it.
    pub fn record_op_snapshot_with_limits(
        repo_path: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        now_ms: u64,
        max_ops: usize,
        expiry_secs: u64,
    ) -> Result<OpSnapshotSummary, CommandError> {
        Self::record_op_snapshot_with_limits_asked(
            repo_path,
            command,
            session_id,
            task_id,
            now_ms,
            max_ops,
            expiry_secs,
            &OpAsk::default(),
        )
    }

    /// The snapshot itself, for an asker that may have stopped waiting.
    ///
    /// The rule: a snapshot is a true pre-op state only if its state was
    /// captured before the asker's deadline, because at the deadline the asker
    /// lets its git write run. So the deadline is checked before the lock, after
    /// the lock is acquired, and again once the state has been read and
    /// immediately before the ref is written. A pass at any of them writes no
    /// ref and no snapshotted row and answers [`OP_DEADLINE_PASSED`]. A ref
    /// whose state was captured in time is a valid pre-op snapshot even if its
    /// write finishes a moment past the deadline, and is kept as a normal one;
    /// there are no late-marked refs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_op_snapshot_with_limits_asked(
        repo_path: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        now_ms: u64,
        max_ops: usize,
        expiry_secs: u64,
        ask: &OpAsk<'_>,
    ) -> Result<OpSnapshotSummary, CommandError> {
        let deadline_passed = || ask.deadline.is_some_and(|deadline| deadline.has_passed());
        if command.trim().is_empty() {
            return Err("Operation command must not be empty".into());
        }
        let repo = validate_repo(repo_path)?;
        #[cfg(test)]
        if let Some(reason) = take_injected_op_snapshot_failure(&repo) {
            return Err(reason.into());
        }
        // Cheap early refusal: no lock to wait for, no state to read.
        if deadline_passed() {
            return Err(OP_DEADLINE_PASSED.into());
        }
        let lock = repo_mutation_lock(&repo);
        let _guard = lock.lock_asked(ask.deadline)?;
        // The lock may have been held by another write for as long as it took
        // for the asker to give up.
        if deadline_passed() {
            return Err(OP_DEADLINE_PASSED.into());
        }
        Self::record_op_snapshot_locked(
            &repo,
            repo_path,
            command,
            session_id,
            task_id,
            now_ms,
            max_ops,
            expiry_secs,
            ask,
        )
    }

    /// Records a pre-operation snapshot under default retention while the
    /// caller already holds `repo_mutation_lock` (never re-acquires or
    /// releases the lock, preserving canonical lock ordering).
    pub(crate) fn record_op_snapshot_under_repo_lock(
        repo: &Path,
        repo_path: &str,
        command: &str,
    ) -> Result<OpSnapshotSummary, CommandError> {
        Self::record_op_snapshot_locked(
            repo,
            repo_path,
            command,
            None,
            None,
            crate::ledger::ids::now_millis(),
            MAX_OPS,
            OP_EXPIRY_SECS,
            &OpAsk::default(),
        )
    }

    /// Removes a newly created op snapshot ref if the guarded operation failed
    /// before mutating Git state. Best-effort CAS delete.
    pub(crate) fn cleanup_unused_op_snapshot(repo: &Path, snapshot: &OpSnapshotSummary) {
        let _ = git_captured(
            repo,
            &["update-ref", "-d", &snapshot.op_ref, &snapshot.snapshot_oid],
        );
    }

    /// Internal snapshot implementation. Caller MUST hold `repo_mutation_lock(repo)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_op_snapshot_locked(
        repo: &Path,
        repo_path: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        now_ms: u64,
        max_ops: usize,
        expiry_secs: u64,
        ask: &OpAsk<'_>,
    ) -> Result<OpSnapshotSummary, CommandError> {
        let deadline_passed = || ask.deadline.is_some_and(|deadline| deadline.has_passed());
        if command.trim().is_empty() {
            return Err("Operation command must not be empty".into());
        }

        let head_ref = read_head_symbolic_ref(repo)?;
        let head_oid = read_head_oid(repo)?;
        let live_refs = read_heads_and_tags(repo)?;
        let made = match ask.stash {
            Some(oid) => Ok(Some(oid.to_string())),
            None => crate::engine::stash::stash_create_in(repo),
        };
        let stash_oid = match made {
            Ok(oid) => oid,
            Err(err) => {
                let lower = err.message().to_ascii_lowercase();
                if lower.contains("unmerged")
                    || lower.contains("needs merge")
                    || lower.contains("cannot save the current index state")
                {
                    None
                } else {
                    return Err(err);
                }
            }
        };
        // Unreadable counts as under way: an undo then refuses and loses nothing.
        let parked = resolve_git_dir(repo)
            .ok()
            .map_or(Some("Git operation"), |git_dir| {
                crate::engine::repo_op::parked_in(&git_dir).unwrap_or(Some("Git operation"))
            })
            .map(str::to_string);
        let tree_oid = resolve_snapshot_tree_oid(repo, head_oid.as_deref())?;
        let absent_oid = repo_absent_oid(repo, head_oid.as_deref(), &live_refs)?;

        let existing_tips = list_op_ref_tips(repo)?;
        let mut next_seq = existing_tips
            .last()
            .map(|(seq, _, _)| seq.saturating_add(1))
            .unwrap_or(1);
        #[cfg(test)]
        if let Some(oid) = head_oid.as_deref() {
            plant_racing_op_refs(repo, oid);
        }
        let created_at = i64::try_from(now_ms / 1000).unwrap_or(i64::MAX);
        let redacted_command = crate::ledger::redact::text(command);

        let mut all_parents: Vec<String> = Vec::new();
        let mut seen_parents: HashSet<String> = HashSet::new();
        for oid in head_oid
            .iter()
            .chain(stash_oid.iter())
            .chain(live_refs.iter().filter_map(|r| r.commit_oid.as_ref()))
        {
            if seen_parents.insert(oid.clone()) {
                all_parents.push(oid.clone());
            }
        }

        let parents: Vec<String> = if all_parents.len() <= OP_SNAPSHOT_PARENT_CAP {
            all_parents
        } else {
            // Keep at most 64 `-p` flags per `commit-tree` call (Windows 32 KiB
            // argv safety) while keeping every ref GC-reachable by chaining
            // overflow parents (`63..`) in reverse into synthetic pin commits
            // (`<= 63` real parents + `1` link to the next pin commit).
            const PIN_REAL_PARENTS: usize = OP_SNAPSHOT_PARENT_CAP - 1;
            const PIN_COMMIT_MESSAGE: &[u8] = b"waylode op-snapshot gc-pin";
            let mut capped = all_parents[..PIN_REAL_PARENTS].to_vec();
            let overflow = &all_parents[PIN_REAL_PARENTS..];
            let mut next_pin: Option<String> = None;
            for chunk in overflow.chunks(PIN_REAL_PARENTS).rev() {
                let mut pin_args: Vec<String> = SNAPSHOT_IDENTITY_ARGS
                    .iter()
                    .map(|a| (*a).to_string())
                    .chain(["commit-tree".to_string(), tree_oid.clone()])
                    .collect();
                for p in chunk {
                    pin_args.push("-p".into());
                    pin_args.push(p.clone());
                }
                if let Some(ref link) = next_pin {
                    pin_args.push("-p".into());
                    pin_args.push(link.clone());
                }
                pin_args.push("-F".into());
                pin_args.push("-".into());
                let pin_arg_refs: Vec<&str> = pin_args.iter().map(String::as_str).collect();
                let pin_run = git_captured_with_stdin(repo, &pin_arg_refs, PIN_COMMIT_MESSAGE)?;
                if !pin_run.success {
                    return Err(format!(
                        "Failed to write op snapshot gc-pin commit object: {}",
                        String::from_utf8_lossy(&pin_run.stderr).trim()
                    )
                    .into());
                }
                let pin_oid = String::from_utf8_lossy(&pin_run.stdout).trim().to_string();
                validate_oid(&pin_oid)?;
                next_pin = Some(pin_oid);
            }
            capped.push(next_pin.expect("overflow chunks must produce head pin commit"));
            capped
        };

        let mut attempt = 0;
        let (op_ref, snapshot_oid) = loop {
            let op_ref = format!("{OP_REF_PREFIX}{next_seq}");
            let payload = OpSnapshotPayload {
                v: OP_SNAPSHOT_VERSION,
                seq: next_seq,
                created_at,
                command: redacted_command.clone(),
                head_ref: head_ref.clone(),
                head_oid: head_oid.clone(),
                stash_oid: stash_oid.clone(),
                refs: live_refs
                    .iter()
                    .map(|r| OpSnapshotRefRecord {
                        refname: r.refname.clone(),
                        oid: r.oid.clone(),
                    })
                    .collect(),
                parked: parked.clone(),
                left: None,
            };
            let snapshot_oid = write_snapshot_commit(repo, &tree_oid, &parents, &payload)?;

            // The state was read above. If the asker has stopped waiting, its write
            // may already have changed the repository, so what was read is not a
            // pre-op state: leave the commit object unreferenced (git gc collects
            // it) and write no ref.
            if deadline_passed() {
                return Err(OP_DEADLINE_PASSED.into());
            }
            // `absent_oid` makes this a create-only compare-and-swap: it never
            // overwrites a ref that appeared after the tips were listed (another
            // process, or a ref the listing could not see). On that collision the
            // next id is tried, bounded, with the payload rebuilt for the new seq.
            let ref_run = git_captured(repo, &["update-ref", &op_ref, &snapshot_oid, absent_oid])?;
            if ref_run.success {
                break (op_ref, snapshot_oid);
            }
            let stderr = String::from_utf8_lossy(&ref_run.stderr).trim().to_string();
            if !stderr.contains("already exists") || attempt + 1 >= OP_SEQ_ATTEMPTS {
                return Err(format!("Failed to record snapshot ref {op_ref}: {stderr}").into());
            }
            log::warn!("op snapshot ref {op_ref} already exists; retrying with the next id");
            let listed_next = list_op_ref_tips(repo)?
                .last()
                .map(|(seq, _, _)| seq.saturating_add(1))
                .unwrap_or(1);
            next_seq = next_seq.saturating_add(1).max(listed_next);
            attempt += 1;
        };

        let keep = if max_ops > 0 { Some(next_seq) } else { None };
        // The ref is durable now, so the snapshot exists whatever retention
        // does next: a failed prune is reported on the snapshot's own ledger
        // row, never as a failed snapshot.
        let prune_error =
            match prune_op_snapshots_locked(repo, created_at, max_ops, expiry_secs, keep) {
                Ok(_) => None,
                Err(err) => {
                    log::warn!(
                        "op snapshot {op_ref} was recorded but retention pruning failed: {}",
                        err.message()
                    );
                    Some(err.message().to_string())
                }
            };

        crate::ledger::record_op_snapshot_event(
            repo_path,
            &redacted_command,
            session_id,
            task_id,
            head_oid.as_deref(),
            &op_ref,
            next_seq,
            stash_oid.as_deref(),
            live_refs.len(),
            prune_error.as_deref(),
            ask.request_id,
            now_ms,
        );

        let refs = live_refs
            .into_iter()
            .map(|r| OpRefEntry {
                refname: r.refname,
                oid: r.oid.clone(),
                current_oid: Some(r.oid),
            })
            .collect();

        Ok(OpSnapshotSummary {
            seq: next_seq,
            op_ref,
            snapshot_oid,
            created_at,
            command: redacted_command,
            head_ref,
            head_oid,
            stash_oid,
            refs,
        })
    }

    /// Evicts expired or over-cap snapshots under `refs/gitpulse/ops/*` without
    /// modifying `.git/config`.
    pub fn prune_op_snapshots(
        repo_path: &str,
        now_secs: i64,
        max_ops: usize,
        expiry_secs: u64,
    ) -> Result<usize, CommandError> {
        let repo = validate_repo(repo_path)?;
        let lock = repo_mutation_lock(&repo);
        let _guard = lock.lock()?;
        prune_op_snapshots_locked(&repo, now_secs, max_ops, expiry_secs, None)
    }

    /// Lists recorded snapshots under `refs/gitpulse/ops/*` newest first,
    /// populating each recorded ref's live `current_oid`.
    pub fn list_op_snapshots(
        repo_path: &str,
        limit: usize,
    ) -> Result<OpSnapshotList, CommandError> {
        let repo = validate_repo(repo_path)?;
        let live_refs = read_heads_and_tags(&repo)?;
        let live_map: HashMap<String, String> =
            live_refs.into_iter().map(|r| (r.refname, r.oid)).collect();
        let mut tips = list_op_ref_tips(&repo)?;
        tips.reverse();
        let mut payloads = read_op_payloads(&repo, &tips);

        let cap = limit.clamp(1, OP_MAX_LIST_LIMIT);
        let mut parsed = Vec::new();
        for (seq, op_ref, snapshot_oid) in tips {
            let Some(payload) = payloads.remove(&op_ref) else {
                continue;
            };
            let refs = payload
                .refs
                .into_iter()
                .map(|r| {
                    let current_oid = live_map.get(&r.refname).cloned();
                    OpRefEntry {
                        refname: r.refname,
                        oid: r.oid,
                        current_oid,
                    }
                })
                .collect();
            parsed.push(OpSnapshotSummary {
                seq,
                op_ref,
                snapshot_oid,
                created_at: payload.created_at,
                command: payload.command,
                head_ref: payload.head_ref,
                head_oid: payload.head_oid,
                stash_oid: payload.stash_oid,
                refs,
            });
        }
        let total = parsed.len();
        let truncated = total > cap;
        parsed.truncate(cap);
        Ok(OpSnapshotList {
            entries: parsed,
            total,
            truncated,
        })
    }

    /// Builds an [`OpUndoPlan`] for snapshot `seq` from the current live refs.
    pub fn prepare_op_undo(repo_path: &str, seq: u64) -> Result<OpUndoPlan, CommandError> {
        let repo = validate_repo(repo_path)?;
        let op_ref = format!("{OP_REF_PREFIX}{seq}");
        let tips = list_op_ref_tips(&repo)?;
        let (_, _, snapshot_oid) = tips
            .into_iter()
            .find(|(s, _, _)| *s == seq)
            .ok_or_else(|| format!("Op snapshot {op_ref} does not exist"))?;
        let payload = read_op_payload(&repo, seq, &op_ref, &snapshot_oid)?;
        let live_refs: HashMap<String, String> = read_heads_and_tags(&repo)?
            .into_iter()
            .map(|r| (r.refname, r.oid))
            .collect();
        let expected_refs = payload
            .refs
            .into_iter()
            .map(|r| OpUndoExpectation {
                expected_oid: live_refs.get(&r.refname).cloned(),
                refname: r.refname,
            })
            .collect();
        Ok(OpUndoPlan {
            seq,
            expected_refs,
            confirm_dirty: false,
            reviewed_since: None,
        })
    }

    /// Formats a snapshot's stored `command` into a concise human-readable
    /// label for menus, palette entries, and Undo/Redo toasts.
    pub fn format_op_snapshot_label(command: &str) -> String {
        let base = command
            .strip_prefix("undo: ")
            .or_else(|| command.strip_prefix("redo: "))
            .unwrap_or(command)
            .trim();
        if base == "git commit (quick)" {
            return "Quick Commit".to_string();
        }
        if base == "git commit --amend" {
            return "Amend Commit".to_string();
        }
        if base.starts_with("git commit --fixup") {
            return "Fixup Commit".to_string();
        }
        if base.starts_with("git commit --squash") {
            return "Squash Commit".to_string();
        }
        if base == "git commit" || base.starts_with("git commit ") {
            return "Commit".to_string();
        }
        if let Some(branch) = base.strip_prefix("git merge --squash ") {
            return format!("Squash Merge '{}'", branch.trim());
        }
        if let Some(branch) = base.strip_prefix("git merge ") {
            return format!("Merge '{}'", branch.trim());
        }
        if let Some(rest) = base.strip_prefix("git reset ") {
            let mode = rest.split_whitespace().next().unwrap_or_default();
            if mode.starts_with("--") {
                return format!("Reset {mode}");
            }
            return "Reset".to_string();
        }
        if base.starts_with("git rebase") {
            return "Rebase".to_string();
        }
        if base.starts_with("git cherry-pick") {
            return "Cherry-Pick".to_string();
        }
        if let Some(branch) = base
            .strip_prefix("git branch -D ")
            .or_else(|| base.strip_prefix("git branch -d "))
        {
            return format!("Delete Branch '{}'", branch.trim());
        }
        if base.starts_with("git branch -f ") {
            return "Force-Move Branch".to_string();
        }
        if base.starts_with("git switch --orphan ") {
            return "Create Orphan Branch".to_string();
        }
        if base.starts_with("waylode restack") {
            return "Restack".to_string();
        }
        if base.starts_with("bulk-resolve-conflicts") {
            return "Bulk Resolve Conflicts".to_string();
        }
        if base == "turn_checkpoint.restore" {
            return "Restore Checkpoint".to_string();
        }
        let clipped: String = base.chars().take(48).collect();
        if clipped.is_empty() {
            "Git Operation".to_string()
        } else {
            clipped
        }
    }

    /// Returns the newest undoable operation snapshot summary with current
    /// live ref expectations, or `None` when no snapshot exists.
    pub fn latest_op_snapshot(repo_path: &str) -> Result<Option<LatestOpSnapshot>, CommandError> {
        let repo = validate_repo(repo_path)?;
        let tips = list_op_ref_tips(&repo)?;
        let Some((seq, op_ref, snapshot_oid)) = tips.into_iter().last() else {
            return Ok(None);
        };
        let payload = read_op_payload(&repo, seq, &op_ref, &snapshot_oid)?;
        let live_refs: HashMap<String, String> = read_heads_and_tags(&repo)?
            .into_iter()
            .map(|r| (r.refname, r.oid))
            .collect();
        let changed_since = op_undo::refs_to_review(&repo, &payload, &live_refs)?;
        let result_known = payload.left.is_some();
        let expected_refs = payload
            .refs
            .into_iter()
            .map(|r| OpUndoExpectation {
                expected_oid: live_refs.get(&r.refname).cloned(),
                refname: r.refname,
            })
            .collect();
        let is_redo = payload.command.starts_with("undo: ");
        let label = Self::format_op_snapshot_label(&payload.command);
        Ok(Some(LatestOpSnapshot {
            seq,
            op_ref,
            created_at: payload.created_at,
            command: payload.command,
            label,
            is_redo,
            head_ref: payload.head_ref,
            head_oid: payload.head_oid,
            has_stash: payload.stash_oid.is_some(),
            expected_refs,
            changed_since,
            result_known,
        }))
    }

    /// Cross-platform core of [`Self::serve_op_record`]. Records an app-side
    /// pre-operation snapshot with deadline enforcement and appends `"unsnapshotted"`
    /// to the ledger on failure so hooks never fail silently.
    pub fn serve_op_record_fields(
        id: &str,
        cwd: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        not_after_send: Instant,
        budget: Duration,
    ) -> Result<serde_json::Value, String> {
        let root = crate::engine::git_cli::find_git_root(Path::new(cwd))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| cwd.to_string());
        let ask = OpAsk {
            stash: None,
            request_id: Some(id),
            deadline: Some(AskerDeadline::new(not_after_send, budget)),
        };
        match Self::record_op_snapshot(&root, command, session_id, task_id, &ask) {
            Ok(summary) => Ok(serde_json::json!({
                "snapshotted": true,
                "seq": summary.seq,
                "op_ref": summary.op_ref,
            })),
            Err(err) => {
                let head_before = validate_repo(&root)
                    .ok()
                    .and_then(|canon| read_head_oid(&canon).ok().flatten());
                crate::ledger::record_unsnapshotted_git_op(
                    &root,
                    command,
                    session_id,
                    task_id,
                    head_before.as_deref(),
                    err.message(),
                    Some(id),
                    crate::ledger::ids::now_millis(),
                );
                Ok(serde_json::json!({
                    "snapshotted": false,
                    "error": err.message(),
                }))
            }
        }
    }

    /// Handles [`crate::desktop::instance::Request::RecordGitOp`] inside the
    /// primary desktop process. Snapshot failures append `"unsnapshotted"` to
    /// the ledger and return `snapshotted: false` so the hook never stays silent.
    ///
    /// `not_after_send` is an instant no later than the asker's send (the
    /// mailbox takes it before greeting the asker). The asker waits a full
    /// [`crate::desktop::instance::OP_RECORD_DEADLINE`] after its send, so the
    /// same budget counted from this instant ends no later than the asker's
    /// wait does: app start <= asker's send, asker waits >= budget after send,
    /// so the app's deadline never falls after the asker gave up. A refusal for a passed deadline is
    /// logged like any other failure (under the request's id), which is also
    /// what settles the hook's "unknown" row for the same write.
    #[cfg(target_os = "macos")]
    pub fn serve_op_record(
        request: &crate::desktop::instance::Request,
        not_after_send: Instant,
    ) -> Result<serde_json::Value, String> {
        let crate::desktop::instance::Request::RecordGitOp {
            id,
            cwd,
            command,
            session_id,
            task_id,
        } = request
        else {
            return Err("not an op-record request".into());
        };
        Self::serve_op_record_fields(
            id,
            cwd,
            command,
            session_id.as_deref(),
            task_id.as_deref(),
            not_after_send,
            crate::desktop::instance::OP_RECORD_DEADLINE,
        )
    }

    /// Non-macOS entrypoint for op-record snapshot handling (delegates to
    /// [`Self::serve_op_record_fields`] with the 2s default op-record budget).
    #[cfg(not(target_os = "macos"))]
    pub fn serve_op_record(
        id: &str,
        cwd: &str,
        command: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        not_after_send: Instant,
    ) -> Result<serde_json::Value, String> {
        Self::serve_op_record_fields(
            id,
            cwd,
            command,
            session_id,
            task_id,
            not_after_send,
            Duration::from_secs(2),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// Git words an empty commit two ways depending on tree state:
    /// "nothing to commit, working tree clean" and "nothing added to commit
    /// but untracked files present". Both exit 1; both mean retry.
    fn is_empty_commit_refusal(error: &str) -> bool {
        let lower = error.to_lowercase();
        lower.contains("nothing to commit") || lower.contains("nothing added to commit")
    }

    #[test]
    fn fixture_email_matches_the_hook_denylist() {
        // The table the shell hooks are tested against too, so the two
        // implementations cannot drift apart.
        let table = include_str!("../../../.githooks/lib/fixture-identity.cases");
        let mut checked = (0, 0);
        for (number, line) in table.lines().enumerate() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let (label, email) = line
                .split_once('\t')
                .unwrap_or_else(|| panic!("fixture-identity.cases:{}: no tab", number + 1));
            let email = email
                .strip_prefix('"')
                .and_then(|quoted| quoted.strip_suffix('"'))
                .unwrap_or(email);
            let expected = match label {
                "fixture" => true,
                "person" => false,
                other => panic!("fixture-identity.cases:{}: label {other:?}", number + 1),
            };
            assert_eq!(
                GitWriter::is_fixture_author_email(email),
                expected,
                "fixture-identity.cases:{}: {email:?} must be a {label}",
                number + 1
            );
            if expected {
                checked.0 += 1;
            } else {
                checked.1 += 1;
            }
        }
        assert!(
            checked.0 >= 20 && checked.1 >= 10,
            "the table must exercise both classes, read {checked:?}"
        );
    }

    fn git_ok(dir: &std::path::Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(args)
            .current_dir(dir)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {}: {err}", args.join(" ")));
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn mark_guarded(dir: &std::path::Path) {
        std::fs::create_dir_all(dir.join(".githooks")).unwrap();
        std::fs::write(dir.join(".githooks/pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
    }

    #[test]
    fn a_guarded_checkout_refuses_the_contract_identity_and_keeps_the_index() {
        let dir = tempfile::TempDir::new().unwrap();
        git_ok(dir.path(), &["init", "-q", "-b", "main"]);
        git_ok(dir.path(), &["config", "user.name", "GitPulse Contract"]);
        git_ok(
            dir.path(),
            &["config", "user.email", "contract@gitpulse.test"],
        );
        git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        mark_guarded(dir.path());
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        git_ok(dir.path(), &["add", "--", "f.txt"]);
        crate::test_support::trust_repo(dir.path());

        let err = GitWriter::commit(dir.path().to_str().unwrap(), "should not land", false)
            .expect_err("fixture identity must be refused");
        assert!(
            err.contains("contract@gitpulse.test"),
            "refusal must name the address, got {err}",
            err = err.message()
        );
        let head = std::process::Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert!(!head.status.success(), "the refused commit must not exist");
        let staged = std::process::Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&staged.stdout).trim(), "f.txt");
    }

    #[test]
    fn a_guarded_checkout_commits_as_a_real_identity() {
        let dir = tempfile::TempDir::new().unwrap();
        git_ok(dir.path(), &["init", "-q", "-b", "main"]);
        git_ok(dir.path(), &["config", "user.name", "Ada"]);
        git_ok(dir.path(), &["config", "user.email", "ada@gitpulse.dev"]);
        git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        mark_guarded(dir.path());
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        git_ok(dir.path(), &["add", "--", "f.txt"]);
        crate::test_support::trust_repo(dir.path());

        GitWriter::commit(dir.path().to_str().unwrap(), "real author", false)
            .expect("a real identity must still commit");
        let email = std::process::Command::new("git")
            .args(["log", "-1", "--format=%ae"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&email.stdout).trim(),
            "ada@gitpulse.dev"
        );
    }

    #[test]
    fn amend_refuses_to_keep_a_fixture_author_after_the_config_is_fixed() {
        let dir = tempfile::TempDir::new().unwrap();
        git_ok(dir.path(), &["init", "-q", "-b", "main"]);
        git_ok(dir.path(), &["config", "user.name", "GitPulse Contract"]);
        git_ok(
            dir.path(),
            &["config", "user.email", "contract@gitpulse.test"],
        );
        git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        git_ok(dir.path(), &["add", "--", "f.txt"]);
        git_ok(dir.path(), &["commit", "-q", "-m", "fixture"]);
        mark_guarded(dir.path());
        git_ok(dir.path(), &["config", "user.name", "Ada"]);
        git_ok(dir.path(), &["config", "user.email", "ada@gitpulse.dev"]);
        crate::test_support::trust_repo(dir.path());

        let err = GitWriter::commit(dir.path().to_str().unwrap(), "rewritten", true)
            .expect_err("amend must not preserve the fixture author");
        assert!(
            err.contains("contract@gitpulse.test"),
            "{err}",
            err = err.message()
        );
        let email = std::process::Command::new("git")
            .args(["log", "-1", "--format=%ae"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&email.stdout).trim(),
            "contract@gitpulse.test"
        );
    }

    /// A guarded checkout whose history was written by a real identity, with a
    /// `side` branch diverged from `main` by one commit each, and whose local
    /// config now names the contract fixture. Returns the checkout and the
    /// `side` tip.
    fn guarded_checkout_with_a_fixture_identity() -> (tempfile::TempDir, String) {
        let dir = tempfile::TempDir::new().unwrap();
        let real = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@gitpulse.dev"];
            full.extend_from_slice(args);
            git_ok(dir.path(), &full);
        };
        git_ok(dir.path(), &["init", "-q", "-b", "main"]);
        git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        git_ok(dir.path(), &["config", "tag.gpgsign", "false"]);
        std::fs::write(dir.path().join("base.txt"), "base\n").unwrap();
        real(&["add", "--", "base.txt"]);
        real(&["commit", "-q", "-m", "base"]);
        real(&["switch", "-q", "-c", "side"]);
        std::fs::write(dir.path().join("side.txt"), "side\n").unwrap();
        real(&["add", "--", "side.txt"]);
        real(&["commit", "-q", "-m", "side"]);
        real(&["switch", "-q", "main"]);
        std::fs::write(dir.path().join("main.txt"), "main\n").unwrap();
        real(&["add", "--", "main.txt"]);
        real(&["commit", "-q", "-m", "main"]);
        // Ignored, so the guard marker leaves the tree clean for a rebase.
        std::fs::write(dir.path().join(".git/info/exclude"), ".githooks/\n").unwrap();
        mark_guarded(dir.path());
        git_ok(dir.path(), &["config", "user.name", "GitPulse Contract"]);
        git_ok(
            dir.path(),
            &["config", "user.email", "contract@gitpulse.test"],
        );
        crate::test_support::trust_repo(dir.path());
        let side = git_stdout(dir.path(), &["rev-parse", "side"]);
        (dir, side)
    }

    /// A trusted checkout on `main` where merging `side` conflicts in `f.txt`.
    fn conflicting_checkout() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@gitpulse.dev"];
            full.extend_from_slice(args);
            git_ok(dir.path(), &full);
        };
        git(&["init", "-q", "-b", "main"]);
        // In the repository, not only on these commands: the merge each test
        // then runs, and the rollback, need an identity too, and a CI runner
        // has no global one (a merge without it fails before it conflicts).
        git(&["config", "user.name", "Ada"]);
        git(&["config", "user.email", "ada@gitpulse.dev"]);
        std::fs::write(dir.path().join("f.txt"), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["switch", "-qc", "side"]);
        std::fs::write(dir.path().join("f.txt"), "side\n").unwrap();
        git(&["commit", "-qam", "side"]);
        git(&["switch", "-q", "main"]);
        std::fs::write(dir.path().join("f.txt"), "main\n").unwrap();
        git(&["commit", "-qam", "main"]);
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn checkout_is_clean(repo: &std::path::Path) {
        assert_eq!(git_stdout(repo, &["status", "--porcelain"]), "");
        assert_eq!(crate::engine::repo_op::detect_kind(repo).unwrap(), None);
    }

    #[test]
    fn rollback_restores_a_conflicted_merge_and_a_conflicted_squash() {
        for flavour in ["merge", "squash"] {
            let dir = conflicting_checkout();
            let repo = dir.path();
            let args: &[&str] = if flavour == "squash" {
                &["merge", "--squash", "side"]
            } else {
                &["merge", "--no-edit", "side"]
            };
            assert!(
                crate::test_support::git_merge_in(repo, args),
                "{flavour}: the fixture merge should conflict"
            );
            GitWriter::rollback_failed_merge_locked(repo)
                .unwrap_or_else(|e| panic!("{flavour}: {e}", e = e.message()));
            checkout_is_clean(repo);
            assert!(
                !repo.join(".git/SQUASH_MSG").exists(),
                "{flavour}: SQUASH_MSG"
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("f.txt")).unwrap(),
                "main\n"
            );
        }
    }

    /// Unmerged entries with no `MERGE_HEAD` or `SQUASH_MSG` are not this
    /// merge's (a conflicted stash pop the user is resolving). They are left
    /// exactly as they are, and said.
    #[test]
    fn rollback_leaves_unmerged_entries_with_no_marker_alone() {
        let dir = conflicting_checkout();
        let repo = dir.path();
        assert!(crate::test_support::git_merge_in(
            repo,
            &["merge", "--no-edit", "side"]
        ));
        std::fs::remove_file(repo.join(".git/MERGE_HEAD")).unwrap();
        let before = std::fs::read_to_string(repo.join("f.txt")).unwrap();
        let refused = GitWriter::rollback_failed_merge_locked(repo).unwrap_err();
        assert!(
            refused.contains("left alone"),
            "{refused}",
            refused = refused.message()
        );
        assert_eq!(std::fs::read_to_string(repo.join("f.txt")).unwrap(), before);
        assert!(!git_stdout(repo, &["ls-files", "--unmerged"]).is_empty());
    }

    /// A gate that refuses the rollback is honoured: asked once, the command
    /// never runs (no fallback to `reset --merge` either), and the refusal is
    /// the error. The conflict stays in the checkout.
    #[test]
    fn rollback_is_not_run_when_the_gate_refuses_it() {
        let dir = conflicting_checkout();
        let repo = dir.path();
        assert!(crate::test_support::git_merge_in(
            repo,
            &["merge", "--no-edit", "side"]
        ));
        let mut asked = Vec::new();
        let refused = GitWriter::rollback_failed_merge_gated(
            repo,
            &git_stdout(repo, &["rev-parse", "side"]),
            &mut |argv: &GateArgv<'_>| {
                asked.push(argv.join(" "));
                Err("policy: no resets".into())
            },
        )
        .unwrap_err();
        assert_eq!(asked, ["merge --abort"]);
        assert!(
            refused.contains("merge --abort")
                && refused.contains("not run")
                && refused.contains("no resets"),
            "{refused}",
            refused = refused.message()
        );
        assert!(repo.join(".git/MERGE_HEAD").exists());
        assert!(!git_stdout(repo, &["ls-files", "--unmerged"]).is_empty());
    }

    /// A `MERGE_HEAD` that is not the commit this call merged is somebody
    /// else's merge (it landed between our merge and the rollback). It is
    /// named, and never aborted.
    #[test]
    fn rollback_never_aborts_a_merge_it_did_not_start() {
        let dir = conflicting_checkout();
        let repo = dir.path();
        assert!(crate::test_support::git_merge_in(
            repo,
            &["merge", "--no-edit", "side"]
        ));
        let foreign = "b".repeat(40);
        let mut asked = Vec::new();
        let refused =
            GitWriter::rollback_failed_merge_gated(repo, &foreign, &mut |argv: &GateArgv<'_>| {
                asked.push(argv.join(" "));
                Ok(())
            })
            .unwrap_err();
        assert!(
            refused.contains("not of the") && refused.contains(&foreign),
            "{refused}",
            refused = refused.message()
        );
        assert!(
            asked.is_empty(),
            "a foreign merge was put to the gate: {asked:?}"
        );
        assert!(repo.join(".git/MERGE_HEAD").exists());
        // The tip it did merge is aborted.
        let side = git_stdout(repo, &["rev-parse", "side"]);
        GitWriter::rollback_failed_merge_gated(repo, &side, &mut |_| Ok(())).unwrap();
        checkout_is_clean(repo);
    }

    #[test]
    fn rollback_with_nothing_to_undo_is_ok() {
        let dir = conflicting_checkout();
        GitWriter::rollback_failed_merge_locked(dir.path()).unwrap();
        checkout_is_clean(dir.path());
    }

    /// Both `merge --abort` and the `reset --merge` it falls back to need the
    /// index lock. A rollback that could not run must say so, not report a
    /// checkout it left parked as restored.
    #[test]
    fn rollback_that_cannot_restore_the_checkout_says_so() {
        let dir = conflicting_checkout();
        let repo = dir.path();
        assert!(crate::test_support::git_merge_in(
            repo,
            &["merge", "--no-edit", "side"]
        ));
        let lock = repo.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        let failed = GitWriter::rollback_failed_merge_locked(repo).unwrap_err();
        assert!(
            failed.contains("merge --abort") && failed.contains("reset --merge"),
            "{failed}",
            failed = failed.message()
        );
        assert!(repo.join(".git/MERGE_HEAD").exists());
        std::fs::remove_file(&lock).unwrap();
        GitWriter::rollback_failed_merge_locked(repo).unwrap();
        checkout_is_clean(repo);
    }

    /// A cherry-pick the user parked is not this merge's to undo.
    #[test]
    fn rollback_leaves_another_operation_alone() {
        let dir = conflicting_checkout();
        let repo = dir.path();
        assert!(
            !git_captured(repo, &["cherry-pick", "side"])
                .unwrap()
                .success
        );
        let refused = GitWriter::rollback_failed_merge_locked(repo).unwrap_err();
        assert!(
            refused.contains("cherry-pick"),
            "{refused}",
            refused = refused.message()
        );
        assert!(repo.join(".git/CHERRY_PICK_HEAD").exists());
    }

    /// Between the steps of a multi-commit cherry-pick or revert the
    /// `*_HEAD` file is gone but the sequencer is not; reset and stash must
    /// still refuse rather than walk away from it.
    #[test]
    fn refuse_if_parked_refuses_between_the_steps_of_a_sequence() {
        for revert in [false, true] {
            let dir = crate::test_support::repo_parked_in_a_sequence(revert);
            let canon = dir.path().canonicalize().unwrap();
            let refused = GitWriter::refuse_if_parked(&canon, "reset")
                .expect_err("a parked sequence must refuse a reset");
            assert!(
                refused.contains(if revert { "revert" } else { "cherry-pick" }),
                "{refused}",
                refused = refused.message()
            );
            assert!(GitWriter::refuse_if_parked(&canon, "stash").is_err());
        }
        let idle = crate::test_support::git_repo();
        crate::test_support::git_in(idle.path(), &["commit", "--allow-empty", "-q", "-m", "x"]);
        let canon = idle.path().canonicalize().unwrap();
        GitWriter::refuse_if_parked(&canon, "reset").expect("an idle repository is not parked");
    }

    fn git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(args)
            .current_dir(dir)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {}: {err}", args.join(" ")));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Every ref and HEAD, so a refused operation can be shown to have written
    /// nothing.
    fn refs_snapshot(dir: &std::path::Path) -> String {
        format!(
            "{}\n{}",
            git_stdout(dir, &["rev-parse", "HEAD"]),
            git_stdout(dir, &["for-each-ref", "--format=%(refname) %(objectname)"])
        )
    }

    fn assert_refused(dir: &std::path::Path, what: &str, result: Result<String, CommandError>) {
        let err = result.expect_err(&format!("{what} must refuse the fixture identity"));
        assert!(
            err.contains("contract@gitpulse.test"),
            "{what}: refusal must name the address, got {err}",
            err = err.message()
        );
        assert!(
            git_stdout(dir, &["status", "--porcelain"]).is_empty(),
            "{what}: a refused operation must leave the tree clean"
        );
    }

    /// `git commit` is not the only command that records an identity. Each of
    /// these writes the configured committer (or tagger) into a new object,
    /// and before the guard reached them a fixture identity in this checkout's
    /// config passed every one.
    #[test]
    fn every_writer_that_records_an_identity_refuses_a_fixture() {
        let pass = &mut |_: &GateArgv<'_>| Ok(());
        for mode in [MergeMode::Default, MergeMode::NoFf, MergeMode::Squash] {
            let (dir, _) = guarded_checkout_with_a_fixture_identity();
            let before = refs_snapshot(dir.path());
            let result = GitWriter::merge_branch(dir.path().to_str().unwrap(), "side", mode, pass);
            assert_refused(dir.path(), &format!("merge {mode:?}"), result);
            assert_eq!(
                refs_snapshot(dir.path()),
                before,
                "merge {mode:?} wrote a ref"
            );
        }

        let (dir, side) = guarded_checkout_with_a_fixture_identity();
        let repo = dir.path().to_str().unwrap();
        let before = refs_snapshot(dir.path());
        assert_refused(
            dir.path(),
            "cherry-pick",
            GitWriter::cherry_pick(repo, std::slice::from_ref(&side), false, false, None),
        );
        assert_refused(
            dir.path(),
            "revert",
            GitWriter::revert(
                repo,
                &[git_stdout(dir.path(), &["rev-parse", "HEAD"])],
                false,
                None,
            ),
        );
        assert_refused(
            dir.path(),
            "annotated tag",
            GitWriter::create_tag(repo, "v9.9.9", None, Some("release"), false, None)
                .map(|()| String::new()),
        );
        assert_refused(
            dir.path(),
            "signed tag",
            GitWriter::create_tag(repo, "v9.9.10", None, Some("signed release"), true, None)
                .map(|()| String::new()),
        );
        assert_refused(dir.path(), "restack", {
            let checks = crate::engine::post_land_restack::Checks {
                auto_resolve: false,
                gate: &|_| Ok(()),
                worktree_free: &|_| Ok(()),
            };
            let base = git_stdout(dir.path(), &["merge-base", "main", "side"]);
            crate::engine::stack_restack::plan(dir.path(), "side", "main", &base)
                .and_then(|plan| {
                    crate::engine::stack_restack::apply(repo, dir.path(), &plan, &checks)
                })
                .map(|done| format!("{done:?}"))
        });
        let base = git_stdout(dir.path(), &["rev-parse", "main~1"]);
        let head = git_stdout(dir.path(), &["rev-parse", "main"]);
        assert_refused(
            dir.path(),
            "interactive rebase",
            GitWriter::execute_rebase_sequence(
                repo,
                &base,
                // A plain pick: a reword would be caught by the commit it runs,
                // and the pick alone is what re-commits as the configured
                // committer.
                &[RebaseStep {
                    commit_id: head,
                    action: RebaseActionKind::Pick,
                }],
            )
            .map(|_| String::new()),
        );
        assert_eq!(
            refs_snapshot(dir.path()),
            before,
            "a refused writer wrote a ref"
        );
    }

    /// The guard refuses what records an identity, not every command near one:
    /// a fast-forward, a lightweight tag and a `--no-commit` replay write no
    /// identity and still work under the same config.
    #[test]
    fn writers_that_record_no_identity_still_run_under_a_fixture_config() {
        let (dir, side) = guarded_checkout_with_a_fixture_identity();
        let repo = dir.path().to_str().unwrap();
        GitWriter::create_tag(repo, "light", None, None, false, None)
            .expect("a lightweight tag has no tagger");
        GitWriter::cherry_pick(repo, std::slice::from_ref(&side), true, false, None)
            .expect("--no-commit records nothing");
        git_ok(dir.path(), &["reset", "-q", "--hard"]);
        git_ok(dir.path(), &["switch", "-q", "-c", "behind", "main~1"]);
        let pass = &mut |_: &GateArgv<'_>| Ok(());
        GitWriter::merge_branch(repo, "main", MergeMode::FfOnly, pass)
            .expect("a fast-forward records nothing");
        assert_eq!(
            git_stdout(dir.path(), &["rev-parse", "HEAD"]),
            git_stdout(dir.path(), &["rev-parse", "main"])
        );
    }

    #[test]
    fn pull_refuses_a_fixture_identity_before_reaching_the_remote() {
        let (dir, _) = guarded_checkout_with_a_fixture_identity();
        // A remote that does not exist: a refusal must come before any fetch.
        git_ok(
            dir.path(),
            &["remote", "add", "origin", "/nonexistent/gitpulse-remote"],
        );
        let before = refs_snapshot(dir.path());
        let err = GitWriter::pull(
            dir.path().to_str().unwrap(),
            Some("origin"),
            Some("main"),
            PullOptions::default(),
        )
        .expect_err("pull must refuse the fixture identity");
        assert!(
            err.contains("contract@gitpulse.test"),
            "{err}",
            err = err.message()
        );
        assert_eq!(refs_snapshot(dir.path()), before);
    }

    #[test]
    fn test_validate_ref_name() {
        assert!(validate_ref_name("feat/auth").is_ok());
        assert!(validate_ref_name("main").is_ok());
        assert!(validate_ref_name("v1.0.0").is_ok());

        assert!(validate_ref_name("-evil").is_err());
        assert!(validate_ref_name("foo bar").is_err());
        assert!(validate_ref_name("refs/../evil").is_err());
        assert!(validate_ref_name("feature.lock").is_err());
        // A ".lock" suffix on ANY component collides with git's lock files,
        // not only when it ends the whole ref.
        assert!(validate_ref_name("feature/foo.lock").is_err());
        assert!(validate_ref_name("foo.lock/bar").is_err());
        assert!(validate_ref_name("feature/lockfile").is_ok());
        assert!(validate_ref_name("foo.lockdown").is_ok());
        assert!(validate_ref_name("branch/").is_err());
        assert!(validate_ref_name(".hidden").is_err());
        assert!(validate_ref_name("foo..bar").is_err());
        assert!(validate_ref_name("@").is_err());
        assert!(validate_ref_name("HEAD@{1}").is_err());
        assert!(validate_ref_name("foo//bar").is_err());
    }

    /// No slash-separated component may start with '.' (git check-ref-format):
    /// "feat/.hidden" must be rejected even though the whole name does not.
    #[test]
    fn test_validate_ref_name_component_dot_rule() {
        assert!(validate_ref_name("feat/.hidden").is_err());
        assert!(validate_ref_name(".hidden/inner").is_err());
        assert!(validate_ref_name("feat/dot.file").is_ok());
        assert!(validate_ref_name("feat/auth").is_ok());
    }

    #[test]
    fn validate_ref_name_rejects_dwim_decoys_overlong_and_protects_gitpulse_refs() {
        for decoy in [
            "refs/refs/heads/main",
            "refs/tags/refs/heads/main",
            "refs/heads/refs/heads/main",
            "refs/remotes/refs/heads/main",
        ] {
            let err = validate_ref_name(decoy).expect_err(&format!("decoy {decoy} must fail"));
            assert!(
                err.message().contains("DWIM decoy"),
                "unexpected error for {decoy}: {}",
                err.message()
            );
        }

        // Exact 1024-byte ref name is allowed; 1025-byte ref name is rejected.
        let exact_1024 = format!("refs/heads/{}", "a".repeat(1024 - "refs/heads/".len()));
        assert_eq!(exact_1024.len(), 1024);
        assert!(validate_ref_name(&exact_1024).is_ok());
        let over_1024 = format!("{exact_1024}b");
        assert_eq!(over_1024.len(), 1025);
        let len_err = validate_ref_name(&over_1024).expect_err("1025-byte ref must be rejected");
        assert!(len_err.message().contains("1024"), "{}", len_err.message());

        // Internal callers (`provenance`, `turn_checkpoint`) still validate `refs/gitpulse/*`.
        assert!(validate_ref_name("refs/gitpulse/green/main").is_ok());
        assert!(validate_ref_name("refs/gitpulse/turns/0123456789abcdef/0001").is_ok());

        // Agent/user mutation helpers protect `refs/gitpulse/*` and block branch-prefixed decoys.
        assert!(validate_agent_ref_name("refs/gitpulse").is_err());
        assert!(validate_agent_ref_name("refs/gitpulse/ops/1").is_err());
        assert!(validate_agent_ref_name("refs/gitpulse/green/main").is_err());
        // So are the refs that hold the only copy of someone's work.
        for reserved in [
            "refs/waylode/retired",
            "refs/waylode/retired/race/lane/1-work",
            "refs/waylode/handoffs",
            "refs/waylode/handoffs/ho-1",
        ] {
            let err = validate_agent_ref_name(reserved).expect_err(reserved);
            assert!(err.message().contains("reserved"), "{}", err.message());
            assert!(GitWriter::delete_branch_argv(reserved, true).is_err());
        }
        // A fetched pull request head and an imported snapshot are ordinary refs.
        assert!(validate_agent_ref_name("refs/waylode/pr/7/head").is_ok());
        assert!(validate_agent_ref_name("refs/waylode/imported/ho-1").is_ok());
        assert!(GitWriter::create_branch_argv("refs/gitpulse/ops/1", None).is_err());
        assert!(GitWriter::delete_branch_argv("refs/gitpulse/ops/1", true).is_err());
        assert!(GitWriter::create_branch_argv("refs/heads/main", None).is_err());
        assert!(GitWriter::create_tag_argv("refs/heads/main", None, None, false, None).is_err());
        assert!(GitWriter::delete_tag_argv("refs/gitpulse/ops/1").is_err());
        assert!(GitWriter::create_branch_argv(&"b".repeat(1025), None).is_err());
        assert!(GitWriter::push_tag_argv("origin", "refs/heads/v1").is_err());
        let repo = init_repo_with_commit();
        let path = repo_path(&repo);
        assert!(GitWriter::checkout_branch_argv(&path, "refs/gitpulse/ops/1").is_err());
        assert!(GitWriter::merge_branch(
            &path,
            "refs/gitpulse/ops/1",
            MergeMode::Default,
            &mut |_| Ok(())
        )
        .is_err());
    }

    #[test]
    fn create_tag_argv_supports_signing_flags_and_rejects_injection() {
        let oid = "a".repeat(40);

        // Unsigned lightweight and annotated stay unchanged.
        assert_eq!(
            GitWriter::create_tag_argv("v1.0.0", None, None, false, None).unwrap(),
            vec!["git", "tag", "v1.0.0"]
        );
        assert_eq!(
            GitWriter::create_tag_argv("v1.0.0", Some(&oid), Some("Release v1.0.0"), false, None)
                .unwrap(),
            vec!["git", "tag", "-a", "v1.0.0", "-m", "Release v1.0.0", &oid]
        );

        // Signed with default key (-s).
        assert_eq!(
            GitWriter::create_tag_argv("v1.1.0", None, Some("Signed release"), true, None).unwrap(),
            vec!["git", "tag", "-s", "v1.1.0", "-m", "Signed release"]
        );

        // Signed with explicit key (-u <keyid>).
        assert_eq!(
            GitWriter::create_tag_argv(
                "v1.2.0",
                Some(&oid),
                Some("Keyed release"),
                true,
                Some("DEADBEEF12345678")
            )
            .unwrap(),
            vec![
                "git",
                "tag",
                "-u",
                "DEADBEEF12345678",
                "v1.2.0",
                "-m",
                "Keyed release",
                &oid
            ]
        );

        // Explicit signing key implies signing even if sign=false.
        assert_eq!(
            GitWriter::create_tag_argv("v1.3.0", None, Some("Keyed"), false, Some("KEY123"))
                .unwrap(),
            vec!["git", "tag", "-u", "KEY123", "v1.3.0", "-m", "Keyed"]
        );

        // Signed tags require a non-empty message.
        assert!(GitWriter::create_tag_argv("v1.4.0", None, None, true, None).is_err());
        assert!(GitWriter::create_tag_argv("v1.4.0", None, Some("   "), true, None).is_err());

        // Reject empty, flag-injection, NUL, and control-char signing keys.
        for bad_key in [
            "",
            "   ",
            "-f",
            "--force",
            "key\0id",
            "key\nid",
            "key\rid",
            "key\x1bid",
        ] {
            assert!(
                GitWriter::create_tag_argv("v1.5.0", None, Some("msg"), true, Some(bad_key))
                    .is_err(),
                "expected bad signing_key {bad_key:?} to be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn create_tag_creates_ssh_signed_tag_via_git_config() {
        use crate::procguard::LockedSpawn;
        let repo = init_repo_with_commit();
        let path = repo_path(&repo);
        let key_dir = tempfile::tempdir().unwrap();
        let key_path = key_dir.path().join("id_ed25519");
        let status = std::process::Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                key_path.to_str().unwrap(),
            ])
            .status_locked()
            .expect("ssh-keygen should be available");
        assert!(status.success(), "ssh-keygen failed");
        let pub_key_path = key_dir.path().join("id_ed25519.pub");

        git_ok(repo.path(), &["config", "gpg.format", "ssh"]);
        git_ok(
            repo.path(),
            &["config", "user.signingkey", pub_key_path.to_str().unwrap()],
        );

        // Default signed tag (-s) using repo's gpg.format=ssh and user.signingkey.
        GitWriter::create_tag(&path, "v2.0.0", None, Some("SSH signed v2.0.0"), true, None)
            .expect("SSH signed tag should succeed");
        let raw_s = git_stdout(repo.path(), &["cat-file", "-p", "refs/tags/v2.0.0"]);
        assert!(
            raw_s.contains("-----BEGIN SSH SIGNATURE-----"),
            "expected SSH signature armor in tag object: {raw_s}"
        );

        // Explicit key signed tag (-u <pub_key_path>).
        GitWriter::create_tag(
            &path,
            "v2.0.1",
            None,
            Some("SSH signed v2.0.1"),
            true,
            Some(pub_key_path.to_str().unwrap()),
        )
        .expect("SSH signed tag with explicit key should succeed");
        let raw_u = git_stdout(repo.path(), &["cat-file", "-p", "refs/tags/v2.0.1"]);
        assert!(
            raw_u.contains("-----BEGIN SSH SIGNATURE-----"),
            "expected SSH signature armor in explicit-key tag object: {raw_u}"
        );
    }

    /// Every row is `(name, git accepts it)`. A name is refused here when git
    /// refuses it (check-ref-format rules 1, 3-10; one-level names allowed),
    /// plus a leading `-`, which git's `--branch` mode also refuses and which
    /// is the argv option-injection guard on every path.
    const REF_NAME_TABLE: &[(&str, bool)] = &[
        // Ordinary names.
        ("main", true),
        ("feat/auth", true),
        ("v1.0.0", true),
        ("a/b/c", true),
        ("refs/heads/x", true),
        // Characters the old shell-metacharacter list refused, which git allows.
        ("a&b", true),
        ("fix/a&b", true),
        ("x(y)", true),
        ("feat(ui)", true),
        ("feat(ui)=x", true),
        ("k=v", true),
        ("a]b", true),
        ("{a}", true),
        ("a{b", true),
        ("a}b", true),
        ("a'b", true),
        ("a\"b", true),
        ("a`b", true),
        ("a;b", true),
        ("a$b", true),
        ("a${IFS}b", true),
        ("a|b", true),
        ("a<b", true),
        ("a>b", true),
        ("a!b", true),
        ("a#b", true),
        ("a%b", true),
        ("a+b", true),
        ("a,b", true),
        // `@`, `.`, `-` and `.lock` are only special in some positions.
        ("a@b", true),
        ("a@", true),
        ("@a", true),
        ("@@", true),
        ("a/@", true),
        ("a-", true),
        ("a/-b", true),
        ("a.b", true),
        ("a.lock.x", true),
        ("a/lockfile", true),
        ("foo.lockdown", true),
        // Other non-ASCII text is ordinary.
        ("ü", true),
        ("日本語/ブランチ", true),
        ("a\u{a0}b", true),
        // Rule 1: a component may not start with `.` or end with `.lock`.
        (".a", false),
        ("a/.b", false),
        (".lock", false),
        ("a.lock", false),
        ("a/b.lock", false),
        ("a.lock/b", false),
        // Rule 3.
        ("a..b", false),
        ("...", false),
        ("..", false),
        (".", false),
        ("a..", false),
        // Rule 4: control characters (DEL included), space, `~ ^ :`.
        ("a b", false),
        ("a\tb", false),
        ("a\nb", false),
        ("a\u{1}b", false),
        ("a\u{7f}b", false),
        ("a~b", false),
        ("a^b", false),
        ("a:b", false),
        // Rule 5: `? * [`. A lone `]` is fine.
        ("a?b", false),
        ("a*b", false),
        ("a[b", false),
        // Rule 6: no leading or trailing `/`, no `//`.
        ("/a", false),
        ("a/", false),
        ("a//b", false),
        // Rule 7.
        ("a.", false),
        ("a/.", false),
        // Rule 8.
        ("x@{1}", false),
        ("a@{b", false),
        ("a/@{u}", false),
        ("@{-1}", false),
        // Rule 9 (also covered below against `--branch`, which differs).
        ("@", false),
        // Rule 10.
        ("a\\b", false),
        // The extras.
        ("", false),
        ("-x", false),
        ("--force", false),
        ("-", false),
        ("a\0b", false),
        // Stricter than git: C1 control code points (see `REF_NAME_C1_ROWS`).
        ("a\u{80}b", false),
        ("a\u{85}b", false),
        ("a\u{9b}b", false),
        ("a\u{9f}b", false),
    ];

    /// The rows of [`REF_NAME_TABLE`] where `validate_ref_name` is deliberately
    /// stricter than git: C1 control code points, which git accepts and which
    /// xterm.js interprets (U+009B is CSI). The git comparison expects git to
    /// ACCEPT each of these and the validator to refuse it; it never skips them.
    const REF_NAME_C1_ROWS: &[&str] = &["a\u{80}b", "a\u{85}b", "a\u{9b}b", "a\u{9f}b"];

    /// Rows `git check-ref-format --branch` answers about something other than
    /// the name: `HEAD` is refused as a branch name, and `@` / `@{-N}` are
    /// expanded to a previously checked-out branch. `validate_ref_name` guards
    /// remote, tag and revision arguments as well, where `HEAD` is a legal
    /// value, so these rows are checked against plain
    /// `check-ref-format --allow-onelevel` (rules 1-10, which is the rule list
    /// the validator implements) instead.
    const REF_NAME_PLAIN_MODE_ROWS: &[&str] = &["HEAD", "@", "@{-1}"];

    /// What git says about `name`: `Some(true)` accepted, `Some(false)` refused
    /// (exit 1 or 128), `None` when git cannot be run at all. Any other exit status
    /// is a usage error, not a verdict, and fails the test.
    ///
    /// `check-ref-format` takes no `--` terminator (exit 129), so a leading
    /// `-` can only be asked of `--branch`, which reads it as a name.
    fn git_ref_verdict(flags: &[&str], name: &str, cwd: &std::path::Path) -> Option<bool> {
        let output = std::process::Command::new("git")
            .arg("check-ref-format")
            .args(flags)
            .arg(name)
            .current_dir(cwd)
            .output_locked()
            .ok()?;
        match output.status.code() {
            Some(0) => Some(true),
            // Plain mode exits 1 on a bad name; `--branch` dies with 128.
            Some(1 | 128) => Some(false),
            other => panic!(
                "git check-ref-format {flags:?} {name:?} exited {other:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        }
    }

    #[test]
    fn ref_name_table_is_decided_by_git_rules_not_a_shell_reject_list() {
        for &(name, accepted) in REF_NAME_TABLE {
            assert_eq!(
                validate_ref_name(name).is_ok(),
                accepted,
                "validate_ref_name({name:?}) should {}",
                if accepted { "accept" } else { "refuse" }
            );
        }
        for name in REF_NAME_PLAIN_MODE_ROWS {
            assert_eq!(
                validate_ref_name(name).is_ok(),
                *name == "HEAD",
                "validate_ref_name({name:?})"
            );
        }
    }

    #[test]
    fn ref_name_table_agrees_with_git_check_ref_format() {
        let cwd = tempfile::TempDir::new().unwrap();
        if git_ref_verdict(&["--allow-onelevel"], "main", cwd.path()).is_none() {
            eprintln!("SKIPPED: git is not runnable here, so there is no oracle to compare to");
            return;
        }
        for &(name, accepted) in REF_NAME_TABLE {
            // argv cannot carry a NUL byte, so git cannot be asked.
            if name.contains('\0') {
                continue;
            }
            let git = git_ref_verdict(&["--branch"], name, cwd.path()).expect("git runs");
            // `--branch` on a plain name is the whole of what a branch needs;
            // the table's `@` and `@{-1}` rows are asked of plain mode below.
            if REF_NAME_PLAIN_MODE_ROWS.contains(&name) {
                continue;
            }
            if REF_NAME_C1_ROWS.contains(&name) {
                // The one intended divergence: git accepts, the validator refuses.
                assert!(
                    git && !accepted && validate_ref_name(name).is_err(),
                    "{name:?} must be accepted by git and refused by validate_ref_name"
                );
                continue;
            }
            assert_eq!(
                git, accepted,
                "the table says {name:?} is {accepted}, but git check-ref-format --branch disagrees"
            );
            assert_eq!(
                validate_ref_name(name).is_ok(),
                git,
                "validate_ref_name({name:?}) disagrees with git check-ref-format --branch"
            );
        }
        for name in REF_NAME_PLAIN_MODE_ROWS {
            let git = git_ref_verdict(&["--allow-onelevel"], name, cwd.path()).expect("git runs");
            assert_eq!(
                validate_ref_name(name).is_ok(),
                git,
                "validate_ref_name({name:?}) disagrees with git check-ref-format --allow-onelevel"
            );
        }
    }

    /// The table is hand-picked; this sweeps every short sequence of the
    /// tokens the rules turn on, so a rule that only bites in combination
    /// (`a/.lock`, `@/{`, `a./b`) cannot hide between rows.
    #[test]
    fn ref_name_sweep_agrees_with_git_check_ref_format() {
        let cwd = tempfile::TempDir::new().unwrap();
        if git_ref_verdict(&["--allow-onelevel"], "main", cwd.path()).is_none() {
            eprintln!("SKIPPED: git is not runnable here, so there is no oracle to compare to");
            return;
        }
        const TOKENS: [&str; 6] = ["a", ".", "/", "@", "{", ".lock"];
        let mut names: Vec<String> = Vec::new();
        let mut frontier: Vec<String> = vec![String::new()];
        for _ in 0..4 {
            let mut next = Vec::new();
            for prefix in &frontier {
                for token in TOKENS {
                    next.push(format!("{prefix}{token}"));
                }
            }
            names.extend(next.iter().cloned());
            frontier = next;
        }
        let mut disagreements = Vec::new();
        for name in &names {
            let git = git_ref_verdict(&["--allow-onelevel"], name, cwd.path()).expect("git runs");
            if validate_ref_name(name).is_ok() != git {
                disagreements.push(format!("{name:?}: git {git}"));
            }
        }
        assert!(
            disagreements.is_empty(),
            "{} of {} names disagree with git: {disagreements:?}",
            disagreements.len(),
            names.len()
        );
    }

    #[test]
    fn a_leading_dash_is_refused_by_every_branch_taking_entry_point() {
        let repo = init_repo_with_commit();
        let path = repo_path(&repo);
        for name in ["-x", "--force", "-", "--orphan"] {
            let refused = |what: &str, result: Result<(), CommandError>| {
                let err = result.expect_err(&format!("{what} must refuse {name:?}"));
                assert!(
                    err.message().starts_with("Invalid ref name"),
                    "{what}({name:?}) was refused for the wrong reason: {err:?}"
                );
            };
            refused(
                "checkout_branch",
                GitWriter::checkout_branch(&path, name).map(|_| ()),
            );
            GitWriter::checkout_detached(&path, name)
                .expect_err("checkout_detached must refuse a leading dash");
            refused("create_branch", GitWriter::create_branch(&path, name, None));
            refused(
                "delete_branch",
                GitWriter::delete_branch(&path, name, false).map(|_| ()),
            );
            refused(
                "rename_branch (old)",
                GitWriter::rename_branch(&path, name, "ok"),
            );
            refused(
                "rename_branch (new)",
                GitWriter::rename_branch(&path, "main", name),
            );
            refused(
                "get_range_diff (from)",
                crate::engine::git_reader::GitReader::get_range_diff(&path, name, "main")
                    .map(|_| ()),
            );
            refused(
                "get_range_diff (to)",
                crate::engine::git_reader::GitReader::get_range_diff(&path, "main", name)
                    .map(|_| ()),
            );
        }
    }

    #[test]
    fn a_branch_with_shell_punctuation_can_be_made_checked_out_diffed_and_deleted() {
        let repo = init_repo_with_commit();
        let path = repo_path(&repo);
        for name in ["fix/a&b", "feat(ui)=x", "k;l$m"] {
            GitWriter::create_branch(&path, name, None).expect("create");
            GitWriter::checkout_branch(&path, name).expect("checkout");
            let file = "touched.txt";
            std::fs::write(repo.path().join(file), format!("on {name}\n")).unwrap();
            git_ok(repo.path(), &["add", "--", file]);
            git_ok(
                repo.path(),
                &["commit", "-q", "-m", "work on the odd branch"],
            );
            let diff = crate::engine::git_reader::GitReader::get_range_diff(&path, "main", name)
                .expect("diff")
                .text;
            assert!(diff.contains(file), "{name}: {diff}");
            GitWriter::checkout_branch(&path, "main").expect("back to main");
            // Force: the branch carries a commit main does not have.
            GitWriter::delete_branch(&path, name, true).expect("delete");
            let listed = git_text(
                &validate_repo(&path).unwrap(),
                &["branch", "--list", "--format=%(refname:short)"],
            )
            .unwrap();
            assert!(
                !listed.lines().any(|line| line == name),
                "{name} should be gone: {listed}"
            );
        }
    }

    /// The destination resolver mirrors sandbox_join_canonical: an existing
    /// leaf is canonicalized and must stay under its canonical parent, a
    /// symlinked leaf is refused outright, a missing leaf stays lexical under
    /// the canonical parent, and non-absolute destinations are refused.
    #[cfg(unix)]
    #[test]
    fn resolve_clone_destination_canonicalizes_and_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let base = tempfile::TempDir::new().unwrap();
        let real = base.path().join("real");
        std::fs::create_dir(&real).unwrap();

        // Happy path: existing directory resolves to its canonical spelling
        // (on macOS TempDir paths live behind /var -> /private/var).
        let resolved = resolve_clone_destination(&real).expect("existing dir resolves");
        let canonical_real = real.canonicalize().unwrap();
        assert_eq!(resolved, canonical_real);

        // Missing leaf: joined lexically onto the CANONICAL parent.
        let missing = base.path().join("real").join("fresh-clone");
        let resolved = resolve_clone_destination(&missing).expect("missing leaf resolves");
        assert_eq!(resolved, canonical_real.join("fresh-clone"));

        // Symlinked final component: refused even when it points INSIDE the
        // parent, because git would write through whatever it targets.
        let link = base.path().join("link");
        symlink(&canonical_real, &link).unwrap();
        let err = resolve_clone_destination(&link).expect_err("symlink leaf must refuse");
        assert!(
            err.contains("symlink"),
            "refusal must name the symlink, got: {err}",
            err = err.message()
        );

        // Relative destination keeps its explicit refusal.
        let err = resolve_clone_destination(Path::new("relative/dest"))
            .expect_err("relative destination must refuse");
        assert!(err.contains("absolute"), "got: {err}", err = err.message());

        // Parent does not exist: cannot establish containment, refuse.
        let orphan = base.path().join("no-such-parent").join("clone");
        assert!(resolve_clone_destination(&orphan).is_err());
    }

    /// Regression (clone destination hardening): a symlinked destination used
    /// to be handed to `git clone` verbatim, so the clone materialized at the
    /// LINK's target — anywhere on disk. The destination must now be refused,
    /// and the link target must stay untouched.
    #[cfg(unix)]
    #[test]
    fn clone_repo_refuses_symlinked_destination_and_leaves_target_untouched() {
        use std::os::unix::fs::symlink;

        let src = init_repo_with_commit();
        let parent = tempfile::TempDir::new().unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        let escape_root = elsewhere.path().join("escape-root");
        std::fs::create_dir(&escape_root).unwrap();

        let link = parent.path().join("innocent-name");
        symlink(&escape_root, &link).unwrap();

        let result = GitWriter::clone_repo(src.path().to_str().unwrap(), link.to_str().unwrap());
        assert!(
            matches!(&result, Err(e) if e.contains("symlink")),
            "symlinked destination must be refused with a reason, got {result:?}"
        );
        let landed: Vec<_> = std::fs::read_dir(&escape_root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(
            landed.is_empty(),
            "nothing may be written through the symlink, found {landed:?}"
        );
    }

    #[test]
    fn test_validate_oid() {
        assert!(validate_oid("a1b2c3d4e5f6").is_ok());
        assert!(validate_oid("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(validate_oid("").is_err());
        assert!(validate_oid("not-hex!").is_err());
        assert!(validate_oid("; rm -rf /").is_err());
    }

    #[test]
    fn test_validate_oid_or_revision() {
        assert!(validate_oid_or_revision("HEAD~3").is_ok());
        assert!(validate_oid_or_revision("HEAD^").is_ok());
        assert!(validate_oid_or_revision("main").is_ok());
        assert!(validate_oid_or_revision("a1b2c3d4").is_ok());
        assert!(validate_oid_or_revision("; rm -rf /").is_err());
        assert!(validate_oid_or_revision("-evil").is_err());
        // Tightened forms: no caller passes ranges or rev:path / reflog /
        // peel syntax, so they are refused (see the fn's caller audit).
        assert!(validate_oid_or_revision("a..b").is_err());
        assert!(validate_oid_or_revision("@{u}").is_err());
        assert!(validate_oid_or_revision("HEAD@{1}").is_err());
        assert!(validate_oid_or_revision("HEAD^{tree}").is_err());
        assert!(validate_oid_or_revision("rev:path.txt").is_err());
    }

    /// The clone transport allowlist: network schemes, file://, local paths
    /// and scp shorthand pass; pseudo-transports and option-shaped URLs fail.
    #[test]
    fn test_validate_clone_url() {
        for good in [
            "https://github.com/acme/gitpulse.git",
            "http://example.com/repo.git",
            "ssh://git@host/team/repo.git",
            "git://host/repo.git",
            "ftps://host/repo.git",
            "ftp://host/repo.git",
            "file:///tmp/some/repo.git",
            "/tmp/local/path",
            "some-relative-name",
            "git@github.com:acme/gitpulse.git",
            "HTTPS://HOST/REPO.GIT",
        ] {
            assert!(validate_clone_url(good).is_ok(), "{good} must be allowed");
        }
        for evil in [
            "ext::sh -c touch /tmp/gitpulse-pwned",
            "fd::9",
            "vsock::1234",
            "weird-scheme::data",
            "-oProxyCommand=evil",
            "",
            "has\0nul",
            "line\nbreak",
        ] {
            assert!(
                validate_clone_url(evil).is_err(),
                "{evil:?} must be rejected"
            );
        }
    }

    /// `scheme://` for a scheme git has no handler of its own for makes git run
    /// `git-remote-<scheme>` from PATH. The check is the inert validator's
    /// allowlist, so a remote this refuses is one that one would also refuse.
    #[test]
    fn clone_url_refuses_a_scheme_git_has_no_built_in_handler_for() {
        for helper in [
            "gopher://host/repo",
            "myhelper://anything",
            "persist://x",
            "rsync://host/repo.git",
            "HTTPX://host/repo.git",
            " -oProxyCommand=evil",
        ] {
            assert!(
                validate_clone_url(helper).is_err(),
                "{helper:?} must be rejected"
            );
        }
        for plain in ["git+ssh://host/repo.git", "ssh+git://host/repo.git"] {
            assert!(validate_clone_url(plain).is_ok(), "{plain} must be allowed");
        }
    }

    pub(super) fn configure_identity(dir: &std::path::Path) {
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            let output = std::process::Command::new("git")
                .args(["config", key, value])
                .current_dir(dir)
                .output_locked()
                .expect("git config");
            assert!(
                output.status.success(),
                "git config {key} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    pub(super) fn init_repo_with_commit() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        configure_identity(dir.path());
        // Windows runners ship `core.autocrlf=true`, which rewrites the file
        // to CRLF on checkout. That is correct git behaviour, so pin it off
        // here rather than loosening the assertion: what this test is about is
        // that discard restored the content, not what EOLs git converts to.
        let output = std::process::Command::new("git")
            .args(["config", "core.autocrlf", "false"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git config");
        assert!(output.status.success());
        std::fs::write(dir.path().join("tracked.txt"), "base\n").unwrap();
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["add", "--", "tracked.txt"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git add");
        assert!(output.status.success());
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                "init",
            ])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git commit");
        assert!(
            output.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(args)
            .current_dir(dir)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {}: {err}", args.join(" ")));
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        if args.first() == Some(&"init") {
            crate::test_support::trust_repo(dir);
        }
    }

    fn git_text(dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(args)
            .current_dir(dir)
            .output_locked()
            .map_err(|err| format!("spawn git {}: {err}", args.join(" ")))?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn repo_path(dir: &tempfile::TempDir) -> String {
        dir.path().to_str().expect("utf-8 repo path").to_string()
    }

    fn init_bare() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init --bare");
        assert!(
            output.status.success(),
            "bare init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_support::trust_repo(dir.path());
        dir
    }

    /// Regression: a pathspec that matches nothing must surface as an error.
    /// The old body discarded both `restore` and `clean` failures and always
    /// returned Ok, so a typo'd path silently read as "discard succeeded".
    #[test]
    fn discard_changes_errors_when_pathspec_matches_nothing() {
        let dir = init_repo_with_commit();
        let result = GitWriter::discard_changes(dir.path().to_str().unwrap(), "ghost.txt");
        assert!(
            result.is_err(),
            "unknown pathspec must not report success, got {:?}",
            result
        );
    }

    #[test]
    fn discard_changes_reverts_tracked_modification() {
        let dir = init_repo_with_commit();
        std::fs::write(dir.path().join("tracked.txt"), "dirty\n").unwrap();
        GitWriter::discard_changes(dir.path().to_str().unwrap(), "tracked.txt")
            .expect("discard of a modified tracked file should succeed");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tracked.txt")).unwrap(),
            "base\n",
            "working-tree content must be restored"
        );
    }

    #[test]
    fn discard_changes_removes_untracked_file() {
        let dir = init_repo_with_commit();
        std::fs::write(dir.path().join("fresh.txt"), "new\n").unwrap();
        // `git restore` fails for an untracked pathspec; the discard still
        // succeeded when `clean` removed the file, so this stays Ok.
        GitWriter::discard_changes(dir.path().to_str().unwrap(), "fresh.txt")
            .expect("discard of an untracked file should succeed");
        assert!(
            !dir.path().join("fresh.txt").exists(),
            "untracked file should be gone"
        );
    }

    #[test]
    fn a_gitignore_rule_is_added_once_and_every_other_byte_stays() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let file = dir.path().join(".gitignore");
        let add = |pattern: &str| GitWriter::add_to_gitignore(root, pattern);

        assert_eq!(GitWriter::gitignore_file_op(root).unwrap(), "create");
        assert!(add("/a [1].txt").unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"/a [1].txt\n");
        assert_eq!(GitWriter::gitignore_file_op(root).unwrap(), "modify");
        assert!(!add("/a [1].txt").unwrap());

        // No newline at the end, CRLF, and a byte that is not UTF-8.
        std::fs::write(&file, b"# \xff\r\n*.log\r\n/dist/").unwrap();
        assert!(!add("*.log").unwrap());
        assert!(!add("/dist/").unwrap());
        assert!(add("*.tmp").unwrap());
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"# \xff\r\n*.log\r\n/dist/\r\n*.tmp\r\n"
        );
    }

    #[test]
    fn a_line_that_is_not_one_ignore_rule_is_refused() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let long = "a".repeat(4097);
        for pattern in [
            "", "  ", "/", "# note", "!keep", "a\nb", "a\rb", "a\0b", &long,
        ] {
            assert!(
                GitWriter::add_to_gitignore(root, pattern).is_err(),
                "{pattern:?}"
            );
        }
        assert!(!dir.path().join(".gitignore").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_gitignore_is_left_as_it_is() {
        let dir = init_repo_with_commit();
        std::fs::write(dir.path().join("rules"), "*.log\n").unwrap();
        std::os::unix::fs::symlink("rules", dir.path().join(".gitignore")).unwrap();
        let root = dir.path().to_str().unwrap();
        assert!(GitWriter::add_to_gitignore(root, "*.tmp").is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("rules")).unwrap(),
            "*.log\n"
        );
    }

    #[test]
    fn restore_file_from_commit_restores_modified_file_without_touching_index() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let c1 = write_commit(&dir, "tracked.txt", "v1\n", "v1");
        let _c2 = write_commit(&dir, "tracked.txt", "v2\n", "v2");

        // Stage an unrelated file so we can verify the index is left untouched.
        std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
        let out = std::process::Command::new("git")
            .args(["add", "--", "staged.txt"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git add");
        assert!(out.status.success());

        GitWriter::restore_file_from_commit(root, &c1, "tracked.txt", false, None)
            .expect("restoring tracked.txt from c1 should succeed");

        assert_eq!(
            std::fs::read_to_string(dir.path().join("tracked.txt")).unwrap(),
            "v1\n",
            "working-tree content must match c1"
        );
        // Verify tracked.txt was NOT staged and staged.txt remains staged.
        let cached = git_text(dir.path(), &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(cached.trim(), "staged.txt");
    }

    #[test]
    fn restore_file_from_commit_recovers_deleted_file_from_parent() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let _c1 = write_commit(&dir, "doomed.txt", "precious\n", "add doomed");

        // Delete doomed.txt in c2.
        let rm = std::process::Command::new("git")
            .args(["rm", "--", "doomed.txt"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git rm");
        assert!(rm.status.success());
        let commit = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                "delete doomed",
            ])
            .current_dir(dir.path())
            .output_locked()
            .expect("git commit");
        assert!(commit.status.success());
        let c2 = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert!(!dir.path().join("doomed.txt").exists());

        // Restoring at c2 fails because doomed.txt is absent there.
        assert!(GitWriter::restore_file_from_commit(root, &c2, "doomed.txt", false, None).is_err());

        // Restoring from c2^ (parent: true) recovers doomed.txt.
        GitWriter::restore_file_from_commit(root, &c2, "doomed.txt", true, None)
            .expect("restoring deleted file with parent=true should succeed");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("doomed.txt")).unwrap(),
            "precious\n"
        );
    }

    #[test]
    fn restore_file_from_commit_rejects_root_commit_parent_restore() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let root_oid = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let err = GitWriter::restore_file_from_commit(root, &root_oid, "tracked.txt", true, None)
            .expect_err("root commit has no parent");
        assert!(
            format!("{err:?}").contains("root commit"),
            "expected clear root-commit error, got: {err:?}"
        );
    }

    #[test]
    fn restore_file_from_commit_rejects_invalid_oid_and_escaping_paths() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let head = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        for bad_oid in ["", "--source=HEAD", "HEAD;rm -rf /", "not-hex!"] {
            assert!(
                GitWriter::restore_file_from_commit_argv(bad_oid, "tracked.txt", false).is_err(),
                "argv builder must reject invalid oid {bad_oid:?}"
            );
            assert!(
                GitWriter::restore_file_from_commit(root, bad_oid, "tracked.txt", false, None)
                    .is_err(),
                "writer must reject invalid oid {bad_oid:?}"
            );
        }

        for bad_path in ["../escape.txt", "/etc/passwd", ".git/config", ""] {
            assert!(
                GitWriter::restore_file_from_commit(root, &head, bad_path, false, None).is_err(),
                "writer must reject escaping/invalid path {bad_path:?}"
            );
        }
    }

    #[test]
    fn restore_file_from_commit_treats_glob_metacharacters_literally() {
        let dir = init_repo_with_commit();
        let root = dir.path().to_str().unwrap();
        let c1 = write_commit(&dir, "a.txt", "a-v1\n", "a v1");
        let _c2 = write_commit(&dir, "a.txt", "a-v2\n", "a v2");

        // A wildcard pathspec must NOT expand to match a.txt.
        let result = GitWriter::restore_file_from_commit(root, &c1, "*.txt", false, None);
        assert!(
            result.is_err(),
            "wildcard pathspec must be treated literally and fail when no file named '*.txt' exists"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a-v2\n",
            "a.txt must remain untouched"
        );
    }

    fn write_commit(dir: &tempfile::TempDir, file: &str, content: &str, msg: &str) -> String {
        std::fs::write(dir.path().join(file), content).unwrap();
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["add", "--", file])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git add");
        assert!(output.status.success());
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                msg,
            ])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git commit");
        assert!(
            output.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .expect("rev-parse");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn head_message(dir: &tempfile::TempDir) -> String {
        let output = std::process::Command::new("git")
            .args(["log", "-1", "--format=%B"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git log");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// Regression (audit B1): Squash folds B into A but must preserve A's
    /// commit message. The old code amended with -m "Squashed commit",
    /// destroying the squashed-into commit's real message.
    #[test]
    fn rebase_squash_preserves_first_commit_message() {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "a.txt", "a\n", "base commit");
        let c_a = write_commit(&dir, "b.txt", "b\n", "add feature A\n\nbody of A");
        let _c_b = write_commit(&dir, "c.txt", "c\n", "add feature B");

        let steps = vec![
            RebaseStep {
                commit_id: c_a.clone(),
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: _c_b.clone(),
                action: RebaseActionKind::Squash,
            },
        ];
        GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
            .expect("pick+squash sequence should succeed");

        let msg = head_message(&dir);
        assert_eq!(
            msg, "add feature A\n\nbody of A",
            "squash must fold into the picked commit without replacing its message"
        );
    }

    /// Regression (audit B2): starting a rebase with uncommitted changes must
    /// be refused up front; the old rollback (`checkout -f`) wiped them.
    #[test]
    fn rebase_refuses_dirty_working_tree_and_leaves_it_intact() {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "a.txt", "a\n", "base commit");
        let c_a = write_commit(&dir, "b.txt", "b\n", "commit A");

        std::fs::write(
            dir.path().join("tracked.txt"),
            "precious uncommitted work\n",
        )
        .unwrap();

        let result = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[RebaseStep {
                commit_id: c_a,
                action: RebaseActionKind::Pick,
            }],
        );
        assert!(result.is_err(), "dirty tree must refuse to rebase");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tracked.txt")).unwrap(),
            "precious uncommitted work\n",
            "uncommitted changes must survive the refusal untouched"
        );
        let branch = std::process::Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert_eq!(
            String::from_utf8(branch.stdout).unwrap().trim(),
            "main",
            "must still be on the original branch after refusal"
        );
    }

    /// A clone of a repository that has `main` and `feature`, left on `main`.
    /// Its remote-tracking branches are `origin/main` and `origin/feature`.
    fn clone_with_remote_feature() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let origin = crate::test_support::git_repo();
        crate::test_support::git_in(
            origin.path(),
            &["commit", "--allow-empty", "-q", "-m", "base"],
        );
        crate::test_support::git_in(origin.path(), &["switch", "-q", "-c", "feature"]);
        crate::test_support::git_in(
            origin.path(),
            &["commit", "--allow-empty", "-q", "-m", "on feature"],
        );
        crate::test_support::git_in(origin.path(), &["switch", "-q", "main"]);
        let parent = tempfile::TempDir::new().unwrap();
        crate::test_support::git_in(
            parent.path(),
            &["clone", "-q", origin.path().to_str().unwrap(), "work"],
        );
        let work = parent.path().join("work").canonicalize().unwrap();
        crate::test_support::trust_repo(&work);
        (origin, parent, work)
    }

    /// The branch HEAD is on, or `None` when it is detached.
    fn attached_branch(repo: &std::path::Path) -> Option<String> {
        git_text(repo, &["symbolic-ref", "-q", "HEAD"])
            .ok()
            .and_then(|name| name.trim().strip_prefix("refs/heads/").map(String::from))
    }

    /// The command palette hands the remote row's name, `origin/feature`. It
    /// is a remote-tracking ref, so the old `checkout origin/feature --`
    /// fallback detached HEAD at it and reported success.
    #[test]
    fn checkout_of_a_remote_tracking_name_lands_on_a_local_tracking_branch() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        let _ = GitWriter::checkout_branch(path, "origin/feature");
        assert_eq!(
            attached_branch(&work).as_deref(),
            Some("feature"),
            "HEAD must be on the local tracking branch, not detached"
        );
        assert_eq!(
            git_text(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"])
                .unwrap()
                .trim(),
            "origin/feature"
        );
    }

    #[test]
    fn checkout_of_a_remote_tracking_name_reuses_an_existing_local_branch() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(&work, &["branch", "feature", "origin/feature"]);
        GitWriter::checkout_branch(path, "origin/feature").expect("switch to the local twin");
        assert_eq!(attached_branch(&work).as_deref(), Some("feature"));
    }

    #[test]
    fn checkout_of_a_tag_or_an_oid_never_detaches_head() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(&work, &["tag", "v-only"]);
        let oid = git_text(&work, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        for name in ["v-only", oid.as_str()] {
            let _ = GitWriter::checkout_branch(path, name);
            assert_eq!(
                attached_branch(&work).as_deref(),
                Some("main"),
                "checkout_branch({name}) must not leave HEAD detached"
            );
            assert!(GitWriter::checkout_branch(path, name).is_err(), "{name}");
        }
    }

    /// A tag sharing its name with a branch: a local branch wins, because it is
    /// what a branch checkout means; with only a remote twin the name is
    /// ambiguous and is refused rather than resolved onto the tag.
    #[test]
    fn checkout_never_resolves_a_branch_name_onto_a_tag() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(&work, &["tag", "feature"]);
        let ambiguous = GitWriter::checkout_branch(path, "feature");
        assert_eq!(
            attached_branch(&work).as_deref(),
            ambiguous.is_ok().then_some("feature").or(Some("main")),
            "HEAD is on the new branch or untouched, never detached on the tag"
        );
        crate::test_support::git_in(&work, &["switch", "-q", "-c", "local-and-tag"]);
        crate::test_support::git_in(&work, &["tag", "local-and-tag"]);
        crate::test_support::git_in(&work, &["switch", "-q", "main"]);
        let outcome = GitWriter::checkout_branch(path, "local-and-tag").expect("the branch");
        assert!(!outcome.detached);
        assert_eq!(attached_branch(&work).as_deref(), Some("local-and-tag"));
    }

    #[test]
    fn checkout_detached_is_the_named_way_to_detach_and_says_so() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(&work, &["tag", "v-only"]);
        let attached = GitWriter::checkout_branch(path, "origin/feature").unwrap();
        assert!(!attached.detached);
        let detached = GitWriter::checkout_detached(path, "v-only").unwrap();
        assert!(detached.detached);
        assert_eq!(attached_branch(&work), None);
        let back = GitWriter::checkout_branch(path, "main").unwrap();
        assert!(!back.detached);
    }

    /// Two remotes carrying the same branch: a bare `feature` is ambiguous and
    /// must not be guessed into a detached checkout, while the qualified name
    /// is exact.
    #[test]
    fn checkout_with_two_remotes_never_detaches() {
        let (origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(
            &work,
            &["remote", "add", "upstream", origin.path().to_str().unwrap()],
        );
        crate::test_support::git_in(&work, &["fetch", "-q", "upstream"]);
        let _ = GitWriter::checkout_branch(path, "feature");
        assert_eq!(attached_branch(&work).as_deref(), Some("main"));
        let _ = GitWriter::checkout_branch(path, "upstream/feature");
        assert_eq!(attached_branch(&work).as_deref(), Some("feature"));
        assert_eq!(
            git_text(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"])
                .unwrap()
                .trim(),
            "upstream/feature"
        );
    }

    /// An unborn HEAD (no commit yet) with a fetched remote branch.
    #[test]
    fn checkout_of_a_remote_branch_works_from_an_unborn_head() {
        let (origin, _parent, _work) = clone_with_remote_feature();
        let fresh = crate::test_support::git_repo();
        let canon = fresh.path().canonicalize().unwrap();
        crate::test_support::git_in(
            &canon,
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        crate::test_support::git_in(&canon, &["fetch", "-q", "origin"]);
        let _ = GitWriter::checkout_branch(canon.to_str().unwrap(), "origin/feature");
        assert_eq!(attached_branch(&canon).as_deref(), Some("feature"));
        assert!(GitWriter::checkout_branch(canon.to_str().unwrap(), "origin/missing").is_err());
    }

    #[test]
    fn a_refused_checkout_on_a_dirty_tree_changes_nothing() {
        let (_origin, _parent, work) = clone_with_remote_feature();
        let path = work.to_str().unwrap();
        crate::test_support::git_in(&work, &["switch", "-q", "feature"]);
        std::fs::write(work.join("clash.txt"), "feature\n").unwrap();
        crate::test_support::git_in(&work, &["add", "clash.txt"]);
        crate::test_support::git_in(&work, &["commit", "-q", "-m", "clash on feature"]);
        crate::test_support::git_in(&work, &["switch", "-q", "main"]);
        std::fs::write(work.join("clash.txt"), "uncommitted\n").unwrap();
        GitWriter::checkout_branch(path, "feature").expect_err("the dirty file would be lost");
        assert_eq!(attached_branch(&work).as_deref(), Some("main"));
        assert_eq!(
            std::fs::read_to_string(work.join("clash.txt")).unwrap(),
            "uncommitted\n"
        );
    }

    /// Regression (audit A7): when every checkout strategy fails, the first
    /// (most meaningful) error must surface, not the last retry's.
    #[test]
    fn checkout_branch_reports_first_error_when_all_strategies_fail() {
        let dir = init_repo_with_commit();
        std::fs::write(dir.path().join("tracked.txt"), "dirty\n").unwrap();
        let err = GitWriter::checkout_branch(dir.path().to_str().unwrap(), "nonexistent-branch")
            .expect_err("missing branch must fail");
        assert!(
            err.contains("nonexistent-branch") || err.message().to_lowercase().contains("invalid"),
            "first error should name the failing ref, got: {err}",
            err = err.message()
        );
    }

    /// The per-repo mutation registry hands out one lock instance per repo
    /// path (canonicalized by validate_repo upstream) and distinct ones for
    /// different repos, so unrelated repos never serialize against each other.
    #[test]
    fn repo_mutation_lock_is_stable_per_repo_and_distinct_across_repos() {
        let dir_a = init_repo_with_commit();
        let dir_b = init_repo_with_commit();
        let canon_a = validate_repo(dir_a.path().to_str().unwrap()).unwrap();
        let canon_b = validate_repo(dir_b.path().to_str().unwrap()).unwrap();
        let l1 = super::repo_mutation_lock(&canon_a);
        let l2 = super::repo_mutation_lock(&canon_a);
        let l3 = super::repo_mutation_lock(&canon_b);
        assert!(Arc::ptr_eq(&l1, &l2), "same repo must yield the same lock");
        assert!(
            !Arc::ptr_eq(&l1, &l3),
            "different repos must not share a lock"
        );
    }

    /// Stress: concurrent mutations on one repo must all land, in either
    /// order, with no lost updates or index.lock failures — the per-repo
    /// mutation lock serializes them before git ever sees a race.
    #[test]
    fn concurrent_commits_on_one_repo_all_land_without_loss() {
        use std::sync::Barrier;
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap().to_string();
        const THREADS: usize = 8;
        const PER_THREAD: usize = 4;
        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for i in 0..PER_THREAD {
                        let file = format!("t{t}_f{i}.txt");
                        let content = format!("thread {t} round {i}\n");
                        std::fs::write(std::path::Path::new(&path).join(&file), content.clone())
                            .unwrap();
                        // Stage→commit spans two lock acquisitions, so a
                        // sibling mutation may consume this thread's staged
                        // entry first and leave `git commit` with nothing to
                        // do. Once HEAD carries our exact content the work
                        // has landed (under a sibling's message), and a
                        // re-stage can never make our own commit non-empty
                        // again — that outcome is success, not a retry.
                        let mut attempts = 0;
                        loop {
                            GitWriter::stage_file(&path, &file)
                                .unwrap_or_else(|e| panic!("stage {t}.{i}: {e}", e = e.message()));
                            match GitWriter::commit(&path, &format!("commit t{t}.{i}"), false) {
                                Ok(_) => break,
                                Err(e) if is_empty_commit_refusal(e.message()) => {
                                    let landed = std::process::Command::new("git")
                                        .args(["show", &format!("HEAD:{file}")])
                                        .current_dir(std::path::Path::new(&path))
                                        .output_locked()
                                        .expect("git show HEAD:path");
                                    if landed.status.success()
                                        && String::from_utf8_lossy(&landed.stdout) == content
                                    {
                                        break;
                                    }
                                    attempts += 1;
                                    assert!(
                                        attempts < 200,
                                        "stage/commit retry never converged for {t}.{i}"
                                    );
                                }
                                Err(e) => panic!("commit {t}.{i}: {e}", e = e.message()),
                            }
                        }
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker thread must not panic");
        }
        // The invariant is no lost updates, not one commit object per worker
        // round: under the shared index a sibling's commit legitimately
        // carries several workers' staged entries in one commit. Pickaxe over
        // each unique content proves it landed exactly once.
        for t in 0..THREADS {
            for i in 0..PER_THREAD {
                let file = format!("t{t}_f{i}.txt");
                let needle = format!("thread {t} round {i}");
                let log = std::process::Command::new("git")
                    .args(["log", "--format=%H", "-S", &needle, "--", &file])
                    .current_dir(dir.path())
                    .output_locked()
                    .unwrap();
                let stdout = String::from_utf8(log.stdout).unwrap();
                let hits: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
                assert_eq!(
                    hits.len(),
                    1,
                    "content of {file} must appear in exactly one commit, found {hits:?}"
                );
            }
        }
    }

    /// Stress: `commit_files` is the atomic stage+commit primitive. Under
    /// concurrency every round must produce its OWN commit — no sibling can
    /// absorb its staged bytes because stage and commit share one lock
    /// acquisition.
    #[test]
    fn concurrent_commit_files_produce_one_commit_per_round() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap().to_string();
        const THREADS: usize = 8;
        const PER_THREAD: usize = 4;
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for i in 0..PER_THREAD {
                        let file = format!("t{t}_f{i}.txt");
                        std::fs::write(
                            std::path::Path::new(&path).join(&file),
                            format!("thread {t} round {i}\n"),
                        )
                        .unwrap();
                        GitWriter::commit_files(
                            &path,
                            &format!("commit t{t}.{i}"),
                            std::slice::from_ref(&file),
                        )
                        .unwrap_or_else(|e| panic!("commit_files {t}.{i}: {e}", e = e.message()));
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker thread must not panic");
        }
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        let stdout = String::from_utf8(log.stdout).unwrap();
        assert_eq!(
            stdout.lines().count(),
            1 + THREADS * PER_THREAD,
            "atomic commit_files must yield exactly one commit per round"
        );
        for t in 0..THREADS {
            for i in 0..PER_THREAD {
                let msg = format!("commit t{t}.{i}");
                assert_eq!(
                    stdout.lines().filter(|l| *l == msg).count(),
                    1,
                    "{msg} must appear exactly once"
                );
            }
        }
    }

    /// `commit_files` must refuse empty inputs instead of silently creating
    /// an empty commit or running `git add` with no pathspec.
    #[test]
    fn commit_files_rejects_empty_inputs() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap().to_string();
        assert!(GitWriter::commit_files(&path, "msg", &[]).is_err());
        assert!(GitWriter::commit_files(&path, "msg", &[String::new()]).is_err());
        assert!(GitWriter::commit_files(&path, "   ", &["a.txt".into()]).is_err());
        assert!(GitWriter::commit_files(&path, "msg", &["../escape.txt".into()]).is_err());
        assert_eq!(head_message(&dir), "init", "no commit may be created");
    }

    #[test]
    fn quick_commit_add_argv_is_add_all() {
        assert_eq!(GitWriter::QUICK_COMMIT_ADD_ARGV, &["add", "--all"]);
    }

    #[test]
    fn quick_commit_refuses_empty_message_and_clean_tree() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let path = dir.path().to_str().unwrap().to_string();
        assert!(GitWriter::quick_commit(&path, "   ").is_err());
        assert!(
            GitWriter::quick_commit(&path, "feat: nothing").is_err(),
            "a clean tree must not produce a commit"
        );
        assert_eq!(head_message(&dir), "init");
    }

    #[test]
    fn quick_commit_stages_unstaged_untracked_and_deletions_but_not_ignored() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let path = dir.path().to_str().unwrap().to_string();
        std::fs::write(dir.path().join(".gitignore"), "secret.txt\n").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "do not commit\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "untracked\n").unwrap();
        std::fs::write(dir.path().join("tracked.txt"), "edited\n").unwrap();
        std::fs::write(dir.path().join("doomed.txt"), "gone soon\n").unwrap();
        GitWriter::commit_files(
            &path,
            "chore: seed extra",
            &["doomed.txt".into(), ".gitignore".into()],
        )
        .expect("seed");
        std::fs::remove_file(dir.path().join("doomed.txt")).unwrap();

        GitWriter::quick_commit(&path, "feat: everything").expect("quick commit");
        assert_eq!(head_message(&dir), "feat: everything");

        let show = std::process::Command::new("git")
            .args(["show", "--name-only", "--pretty=format:", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git show");
        let names = String::from_utf8(show.stdout).unwrap();
        assert!(
            names.contains("new.txt"),
            "untracked file must be committed: {names}"
        );
        assert!(
            names.contains("tracked.txt"),
            "unstaged edit must be committed: {names}"
        );
        assert!(
            names.contains("doomed.txt"),
            "deletion must be committed: {names}"
        );
        assert!(
            !names.contains("secret.txt"),
            "ignored untracked file must stay untracked: {names}"
        );
        assert!(dir.path().join("secret.txt").exists());
    }

    /// Linked worktrees must share the mutation lock keyed by the common git
    /// dir, so two tabs of the same repository serialize instead of racing
    /// on refs while each holding a different working-tree mutex.
    #[test]
    fn repo_mutation_lock_is_shared_across_linked_worktrees() {
        let dir = init_repo_with_commit();
        let parent = tempfile::TempDir::new().unwrap();
        let wt = parent.path().join("agent-wt");
        crate::engine::worktree::add_worktree(
            dir.path().to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("agent/lock-share"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&wt);
        let canon_main = validate_repo(dir.path().to_str().unwrap()).unwrap();
        let canon_wt = validate_repo(wt.to_str().unwrap()).unwrap();
        assert_ne!(
            canon_main, canon_wt,
            "worktree working directory is distinct from the main checkout"
        );
        let l_main = super::repo_mutation_lock(&canon_main);
        let l_wt = super::repo_mutation_lock(&canon_wt);
        assert!(
            Arc::ptr_eq(&l_main, &l_wt),
            "main checkout and linked worktree must share one mutation lock"
        );
    }

    /// A lock file that cannot be opened used to panic with the in-process mutex
    /// held, which then refused every conflict resolution until a restart.
    #[test]
    fn a_mutation_lock_that_cannot_be_taken_fails_one_operation_and_not_the_next() {
        let dir = init_repo_with_commit();
        let repo = repo_path(&dir);
        let locks = dir.path().join(".git").join("gitpulse");
        std::fs::write(dir.path().join("new.txt"), "new\n").unwrap();
        let branch = || GitWriter::create_branch(&repo, "later", None);
        let stage = || GitWriter::stage_file(&repo, "new.txt");

        // A directory where the lock file belongs cannot be opened for writing.
        for name in ["mutation.lock", "worktree.lock"] {
            std::fs::create_dir_all(locks.join(name)).unwrap();
        }
        for (what, failed) in [("branch", branch()), ("stage", stage())] {
            let error = failed.expect_err(what);
            assert!(
                error
                    .message()
                    .contains("cannot open repository mutation lock"),
                "{what}: {}",
                error.message()
            );
        }

        for name in ["mutation.lock", "worktree.lock"] {
            std::fs::remove_dir(locks.join(name)).unwrap();
        }
        branch().expect("a branch once the lock can be opened");
        stage().expect("staging once the lock can be opened");
    }

    #[test]
    fn a_mutation_that_panicked_does_not_refuse_the_next_one() {
        let dir = init_repo_with_commit();
        let lock = super::worktree_mutation_lock(&validate_repo(&repo_path(&dir)).unwrap());
        let held = lock.clone();
        std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            panic!("a mutation failed");
        })
        .join()
        .expect_err("the thread panicked");
        assert!(lock.lock().is_ok());
    }

    const MUTATION_LOCK_HOLD_CHILD: &str =
        "engine::git_writer::tests::repo_mutation_lock_hold_child";
    const MUTATION_LOCK_RACE_CHILD: &str =
        "engine::git_writer::tests::repo_mutation_lock_race_child";
    const ENV_MUTATION_REPO: &str = "GITPULSE_TEST_MUTATION_REPO";
    const ENV_MUTATION_READY: &str = "GITPULSE_TEST_MUTATION_READY";
    const ENV_MUTATION_RELEASE: &str = "GITPULSE_TEST_MUTATION_RELEASE";
    const ENV_MUTATION_TAG: &str = "GITPULSE_TEST_MUTATION_TAG";

    #[test]
    fn repo_mutation_lock_hold_child() {
        let Ok(repo) = std::env::var(ENV_MUTATION_REPO) else {
            return;
        };
        let ready = std::env::var(ENV_MUTATION_READY).expect("ready marker");
        let release = std::env::var(ENV_MUTATION_RELEASE).expect("release marker");
        crate::test_support::trust_repo(std::path::Path::new(&repo));
        let canon = validate_repo(&repo).expect("valid repo");
        let lock = super::repo_mutation_lock(&canon);
        let _guard = lock.lock().expect("acquire lock in child");
        std::fs::write(&ready, b"locked").expect("write ready marker");
        let wait_limit = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !std::path::Path::new(&release).exists() {
            assert!(
                std::time::Instant::now() < wait_limit,
                "parent never released child lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn repo_mutation_lock_race_child() {
        let Ok(repo) = std::env::var(ENV_MUTATION_REPO) else {
            return;
        };
        let tag = std::env::var(ENV_MUTATION_TAG).expect("worker tag");
        crate::test_support::trust_repo(std::path::Path::new(&repo));
        for i in 0..4 {
            let file = format!("proc_{tag}_{i}.txt");
            std::fs::write(
                std::path::Path::new(&repo).join(&file),
                format!("from {tag} round {i}\n"),
            )
            .expect("write file");
            GitWriter::commit_files(&repo, &format!("proc-{tag}-{i}"), &[file])
                .unwrap_or_else(|e| panic!("child {tag} round {i} failed: {}", e.message()));
        }
    }

    #[test]
    fn repo_mutation_lock_serializes_across_processes_and_respects_asker_deadline() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let repo = repo_path(&dir);
        let canon = validate_repo(&repo).unwrap();
        let markers = tempfile::TempDir::new().unwrap();
        let ready = markers.path().join("ready");
        let release = markers.path().join("release");

        // 1. Child process holds `<common>/gitpulse/mutation.lock`; parent must
        //    see `WouldBlock` on `try_lock`, and `record_op_snapshot_with_limits_asked`
        //    must abort cleanly once `AskerDeadline` passes.
        let (mut hold_cmd, _hold_harness) =
            crate::test_support::isolated_libtest_command(MUTATION_LOCK_HOLD_CHILD);
        let mut holder = hold_cmd
            .env(ENV_MUTATION_REPO, &repo)
            .env(ENV_MUTATION_READY, &ready)
            .env(ENV_MUTATION_RELEASE, &release)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn lock-holder child");

        let wait_limit = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !ready.exists() {
            if let Some(status) = holder.try_wait().expect("poll holder") {
                let out = holder.wait_with_output().expect("collect holder output");
                panic!(
                    "holder child exited early ({status}): stdout={} stderr={}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            assert!(
                std::time::Instant::now() < wait_limit,
                "holder child never acquired mutation.lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let parent_lock = super::repo_mutation_lock(&canon);
        assert!(
            matches!(
                parent_lock.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ),
            "parent try_lock must observe child's cross-process flock"
        );

        let ask = super::OpAsk {
            stash: None,
            request_id: Some("cross-proc-deadline"),
            deadline: Some(super::AskerDeadline {
                expires_at: std::time::Instant::now() + std::time::Duration::from_millis(80),
                now: std::time::Instant::now,
            }),
        };
        let err = GitWriter::record_op_snapshot_with_limits_asked(
            &repo,
            "git reset --hard HEAD",
            None,
            None,
            1_700_000_000_000,
            super::MAX_OPS,
            super::OP_EXPIRY_SECS,
            &ask,
        )
        .expect_err(
            "snapshot must abort when AskerDeadline passes while child holds mutation.lock",
        );
        assert!(
            err.message().contains("deadline"),
            "expected deadline refusal, got: {}",
            err.message()
        );
        assert!(
            GitWriter::list_op_snapshots(&repo, 10)
                .expect("list")
                .entries
                .is_empty(),
            "no snapshot ref may be written after deadline refusal"
        );

        std::fs::write(&release, b"go").expect("release holder");
        let hold_status = holder.wait().expect("wait holder");
        assert!(hold_status.success(), "holder child failed");

        // 2. Two child processes racing `GitWriter::commit_files` serialize
        //    cleanly through `mutation.lock` with zero index.lock failures.
        let mut children = Vec::new();
        for tag in ["p1", "p2"] {
            let (mut race_cmd, race_harness) =
                crate::test_support::isolated_libtest_command(MUTATION_LOCK_RACE_CHILD);
            let child = race_cmd
                .env(ENV_MUTATION_REPO, &repo)
                .env(ENV_MUTATION_TAG, tag)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn_locked()
                .expect("spawn race child");
            children.push((tag, child, race_harness));
        }
        for (tag, child, _harness) in children {
            let output = child.wait_with_output().expect("wait race child");
            assert!(
                output.status.success(),
                "race child {tag} failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let log = git_text(dir.path(), &["log", "--format=%s"]).expect("log");
        for tag in ["p1", "p2"] {
            for i in 0..4 {
                let msg = format!("proc-{tag}-{i}");
                assert!(log.lines().any(|l| l == msg), "missing commit {msg}");
            }
        }
    }

    /// A stale `.git/index.lock` from a concurrent agent must be retried, not
    /// surfaced as a hard failure, once the other process drops it.
    #[test]
    fn stage_retries_while_index_lock_is_held_then_released() {
        let dir = init_repo_with_commit();
        std::fs::write(dir.path().join("tracked.txt"), "dirty\n").unwrap();
        let lock_path = dir.path().join(".git").join("index.lock");
        std::fs::write(&lock_path, b"").unwrap();
        let lock_clone = lock_path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let _ = std::fs::remove_file(lock_clone);
        });
        GitWriter::stage_file(dir.path().to_str().unwrap(), "tracked.txt")
            .expect("stage must succeed after the contended lock is released");
    }

    /// `feature`, `count` commits above `main`'s one commit, left checked out.
    /// Returns the directory, `main`'s tip and the commits oldest first.
    fn feature_ahead_of_main(count: usize) -> (tempfile::TempDir, String, Vec<String>) {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "base.txt", "base\n", "base commit");
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "-b", "feature"]);
        let commits = (0..count)
            .map(|i| {
                write_commit(
                    &dir,
                    &format!("f{i:02}.txt"),
                    &format!("{i}\n"),
                    &format!("feature {i:02}"),
                )
            })
            .collect();
        (dir, base, commits)
    }

    fn picks(commits: &[String]) -> Vec<RebaseStep> {
        commits
            .iter()
            .map(|commit_id| RebaseStep {
                commit_id: commit_id.clone(),
                action: RebaseActionKind::Pick,
            })
            .collect()
    }

    fn commits_above(dir: &tempfile::TempDir, onto: &str) -> usize {
        git_text(
            dir.path(),
            &["rev-list", "--count", &format!("{onto}..feature")],
        )
        .unwrap()
        .trim()
        .parse()
        .unwrap()
    }

    #[test]
    fn replay_argv_emits_origin_flag_only_for_cherry_pick_commits() {
        let commits = vec!["1111111".to_string(), "2222222".to_string()];

        assert_eq!(
            GitWriter::replay_argv("cherry-pick", &commits, false, true, None).unwrap(),
            vec![
                "git",
                "cherry-pick",
                "--no-edit",
                "-x",
                "1111111",
                "2222222"
            ]
        );
        assert_eq!(
            GitWriter::replay_argv("cherry-pick", &commits, false, false, None).unwrap(),
            vec!["git", "cherry-pick", "--no-edit", "1111111", "2222222"]
        );
        assert_eq!(
            GitWriter::replay_argv("cherry-pick", &commits, true, true, None).unwrap(),
            vec!["git", "cherry-pick", "--no-commit", "1111111", "2222222"]
        );
        assert_eq!(
            GitWriter::replay_argv("revert", &commits, false, true, None).unwrap(),
            vec!["git", "revert", "--no-edit", "1111111", "2222222"]
        );
    }

    #[test]
    fn replay_argv_names_the_parent_of_one_merge_commit() {
        let one = vec!["1111111".to_string()];
        assert_eq!(
            GitWriter::replay_argv("cherry-pick", &one, false, true, Some(1)).unwrap(),
            vec![
                "git",
                "cherry-pick",
                "--no-edit",
                "-x",
                "-m",
                "1",
                "1111111"
            ]
        );
        assert_eq!(
            GitWriter::replay_argv("revert", &one, true, false, Some(2)).unwrap(),
            vec!["git", "revert", "--no-commit", "-m", "2", "1111111"]
        );
        assert!(GitWriter::replay_argv("revert", &one, false, false, Some(0)).is_err());
        let two = vec!["1111111".to_string(), "2222222".to_string()];
        assert!(GitWriter::replay_argv("revert", &two, false, false, Some(1)).is_err());
    }

    /// `feature` merged into `main`, which had moved on: `f00.txt` came with
    /// the merge and `main.txt` was on `main`.
    #[test]
    fn a_merge_commit_is_reverted_and_cherry_picked_against_the_parent_named() {
        let (dir, base, commits) = feature_ahead_of_main(1);
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["checkout", "-q", "main"]);
        write_commit(&dir, "main.txt", "main\n", "main work");
        git_in(dir.path(), &["merge", "-q", "--no-edit", "feature"]);
        let merge = head_oid(&dir);
        let merged = std::slice::from_ref(&merge);
        let has = |file: &str| dir.path().join(file).exists();

        // What there is no parent for is refused with nothing changed.
        assert!(GitWriter::revert(path, merged, false, None).is_err());
        assert!(GitWriter::revert(path, merged, false, Some(3)).is_err());
        assert!(GitWriter::revert(path, &commits, false, Some(1)).is_err());
        assert_eq!(head_oid(&dir), merge);
        assert!(crate::engine::repo_op::detect_kind(dir.path())
            .unwrap()
            .is_none());

        GitWriter::revert(path, merged, false, Some(1)).expect("revert the merge");
        assert!(!has("f00.txt"), "what the merge brought in is gone");
        assert!(has("main.txt"), "the first parent's work stays");

        git_in(dir.path(), &["checkout", "-q", "-b", "elsewhere", &base]);
        GitWriter::cherry_pick(path, merged, false, true, Some(1)).expect("pick the merge");
        assert!(has("f00.txt") && !has("main.txt"));
        let body = git_text(dir.path(), &["log", "-1", "--format=%B"]).unwrap();
        assert!(body.contains(&merge), "-x still records the origin: {body}");
    }

    #[test]
    fn cherry_pick_rejects_record_origin_combined_with_no_commit() {
        let (dir, _base, commits) = feature_ahead_of_main(1);
        let repo = dir.path().to_str().unwrap();
        let err = GitWriter::cherry_pick(repo, &commits, true, true, None)
            .expect_err("record_origin with no_commit must be rejected");
        assert!(
            err.message().contains("-x") && err.message().contains("--no-commit"),
            "unexpected error message: {}",
            err.message()
        );
    }

    #[test]
    fn cherry_pick_with_record_origin_writes_trailer_and_replays_batch_oldest_first() {
        let (dir, base, commits) = feature_ahead_of_main(3);
        let repo = dir.path().to_str().unwrap();
        // Switch back to main at `base` so all 3 feature commits can be replayed cleanly.
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "main"]);
        assert_eq!(head_oid(&dir), base);

        GitWriter::cherry_pick(repo, &commits, false, true, None)
            .expect("oldest-first batch cherry-pick with -x should land cleanly");

        let replayed: Vec<String> = git_text(
            dir.path(),
            &["rev-list", "--reverse", &format!("{base}..HEAD")],
        )
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
        assert_eq!(replayed.len(), 3);

        for (index, (replayed_oid, source_oid)) in replayed.iter().zip(commits.iter()).enumerate() {
            let body = git_text(dir.path(), &["log", "-1", "--format=%B", replayed_oid]).unwrap();
            let expected_trailer = format!("(cherry picked from commit {source_oid})");
            assert!(
                body.contains(&expected_trailer),
                "commit {index} missing origin trailer {expected_trailer:?}: {body:?}"
            );
            assert!(
                dir.path().join(format!("f{index:02}.txt")).exists(),
                "expected file f{index:02}.txt from commit {index}"
            );
        }
    }

    #[test]
    fn bisect_start_parks_a_session_that_the_banner_can_end() {
        use crate::engine::repo_op::{detect_kind, OperationKind};
        let (dir, base, commits) = feature_ahead_of_main(5);
        let path = dir.path().to_str().unwrap();

        // A revision git does not know is refused as one, not read as a path.
        assert!(GitWriter::bisect_start(path, "HEAD", "no-such-revision").is_err());
        // Good and bad the wrong way round: git refuses and leaves nothing behind.
        assert!(GitWriter::bisect_start(path, &base, "HEAD").is_err());
        assert_eq!(detect_kind(dir.path()).unwrap(), None);
        assert_eq!(head_oid(&dir), commits[4]);

        let said = GitWriter::bisect_start(path, "HEAD", &base).expect("bisect starts");
        assert!(said.starts_with("Bisecting: "), "{said}");
        assert_eq!(
            detect_kind(dir.path()).unwrap(),
            Some(OperationKind::Bisect)
        );
        assert!(commits[..4].contains(&head_oid(&dir)), "a commit to test");

        let again = GitWriter::bisect_start(path, "HEAD", &base).expect_err("already bisecting");
        assert!(again.message().contains("bisect"), "{}", again.message());

        git_in(dir.path(), &["bisect", "reset"]);
        assert_eq!(head_oid(&dir), commits[4], "ending it goes back");
    }

    #[test]
    fn bisect_start_argv_separates_revisions_from_paths_and_refuses_flags() {
        assert_eq!(
            GitWriter::bisect_start_argv("HEAD", "v1.0").unwrap(),
            ["git", "bisect", "start", "HEAD", "v1.0", "--"]
        );
        assert!(GitWriter::bisect_start_argv("--no-checkout", "v1.0").is_err());
        assert!(GitWriter::bisect_start_argv("HEAD", "").is_err());
    }

    /// The modal plans from the newest 12 graph rows. On a branch 20 commits
    /// ahead that plan used to succeed and `branch -f` dropped the 8 oldest.
    #[test]
    fn rebase_refuses_a_plan_that_covers_only_the_newest_part_of_the_range() {
        let (dir, _base, commits) = feature_ahead_of_main(20);
        let tip = head_oid(&dir);

        let err = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            "main",
            &picks(&commits[8..]),
        )
        .expect_err("a plan that omits the 8 oldest commits must be refused");

        let message = err.message();
        assert!(
            message.contains("12") && message.contains("20"),
            "the refusal names both counts: {message}"
        );
        assert_eq!(head_oid(&dir), tip, "feature must keep its tip");
        assert_eq!(commits_above(&dir, "main"), 20);
        let branch = git_text(dir.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(branch.trim(), "feature", "HEAD must stay on its branch");
    }

    /// A plan that names every commit still works, with drops and squashes,
    /// and `onto` may be an oid.
    #[test]
    fn rebase_accepts_a_full_permutation_with_a_drop_and_a_squash() {
        let (dir, base, commits) = feature_ahead_of_main(20);
        let mut steps = picks(&commits);
        steps[5].action = RebaseActionKind::Drop;
        steps[7].action = RebaseActionKind::Squash;

        GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
            .expect("a plan naming all 20 commits is applied");

        assert_eq!(
            commits_above(&dir, &base),
            18,
            "20 less a drop and a squash"
        );
        assert!(
            !dir.path().join("f05.txt").exists(),
            "the dropped file is gone"
        );
        assert!(
            dir.path().join("f07.txt").exists(),
            "the squashed file is kept"
        );
    }

    #[test]
    fn commit_with_fixup_and_squash_targets_emits_expected_messages_and_rejects_invalid_combos() {
        let (dir, _base, commits) = feature_ahead_of_main(2);
        let path = dir.path().to_str().unwrap();
        let target = commits[0].clone();

        // Stage a change and create a --fixup commit with empty message
        std::fs::write(dir.path().join("fixup_a.txt"), "fixup\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "fixup_a.txt"]);
        GitWriter::commit_with_session_and_target(
            path,
            "",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            None,
        )
        .expect("fixup commit with empty message succeeds");
        let fixup_msg = git_text(dir.path(), &["log", "-1", "--format=%s"]).unwrap();
        assert!(
            fixup_msg.trim().starts_with("fixup! "),
            "expected fixup! prefix, got: {fixup_msg}"
        );

        // Stage a change and create a --squash commit with empty message (--no-edit)
        std::fs::write(dir.path().join("squash_a.txt"), "squash\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "squash_a.txt"]);
        GitWriter::commit_with_session_and_target(
            path,
            "",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            None,
            Some(&target),
        )
        .expect("squash commit with empty message succeeds via --no-edit");
        let squash_msg = git_text(dir.path(), &["log", "-1", "--format=%s"]).unwrap();
        assert!(
            squash_msg.trim().starts_with("squash! "),
            "expected squash! prefix, got: {squash_msg}"
        );

        // Reject invalid combinations
        assert!(GitWriter::commit_with_session_and_target(
            path,
            "",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            Some(&target),
        )
        .is_err());
        assert!(GitWriter::commit_with_session_and_target(
            path,
            "",
            true,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            None,
        )
        .is_err());
    }

    #[test]
    fn commit_argv_carries_signoff_and_the_signing_choice() {
        let argv = |amend, message: &str, fixup, options| {
            GitWriter::commit_argv(
                message,
                amend,
                true,
                fixup,
                FixupMode::Standard,
                None,
                options,
            )
            .unwrap()
            .join(" ")
        };
        let options = |signoff, sign| CommitOptions { signoff, sign };
        assert_eq!(
            argv(false, "m", None, CommitOptions::default()),
            "git commit -m m --no-verify"
        );
        assert_eq!(
            argv(false, "m", None, options(true, None)),
            "git commit -m m --signoff --no-verify"
        );
        assert_eq!(
            argv(true, "", None, options(true, Some(true))),
            "git commit --amend --no-edit --signoff --gpg-sign --no-verify"
        );
        assert_eq!(
            argv(false, "", Some("deadbeef"), options(false, Some(false))),
            "git commit --fixup=deadbeef --no-gpg-sign --no-verify"
        );
    }

    #[test]
    fn signoff_is_added_once_by_commit_amend_and_quick_commit() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap();
        let signoff = CommitOptions {
            signoff: true,
            sign: None,
        };
        let trailers = || {
            git_text(
                dir.path(),
                &[
                    "log",
                    "-1",
                    "--format=%(trailers:key=Signed-off-by,valueonly)",
                ],
            )
            .unwrap()
            .trim()
            .to_string()
        };
        let ident = git_text(dir.path(), &["var", "GIT_COMMITTER_IDENT"]).unwrap();
        let expected = ident[..=ident.find('>').unwrap()].to_string();

        std::fs::write(dir.path().join("tracked.txt"), "one\n").unwrap();
        GitWriter::quick_commit_with_options(
            path,
            "feat: quick",
            SecretPolicy::Enforce,
            false,
            None,
            signoff,
        )
        .expect("quick commit with sign-off");
        assert_eq!(trailers(), expected);

        let commit = |message: &str, amend| {
            GitWriter::commit_with_options(
                path,
                message,
                amend,
                SecretPolicy::Enforce,
                false,
                None,
                None,
                FixupMode::Standard,
                None,
                signoff,
            )
        };
        commit("", true).expect("amend keeping the message");
        assert_eq!(trailers(), expected, "an amend does not repeat the trailer");

        std::fs::write(dir.path().join("tracked.txt"), "two\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        commit("feat: staged", false).expect("commit with sign-off");
        assert_eq!(trailers(), expected);
    }

    /// The choice outranks `commit.gpgSign` both ways. The signing program does
    /// not exist, so a commit git tries to sign fails and the others land.
    #[test]
    fn the_signing_choice_outranks_the_configured_default() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap();
        let missing = dir.path().join("no-such-signer");
        git_in(dir.path(), &["config", "gpg.format", "openpgp"]);
        git_in(
            dir.path(),
            &["config", "gpg.program", missing.to_str().unwrap()],
        );
        let commit = |configured: &str, sign: Option<bool>| {
            git_in(dir.path(), &["config", "commit.gpgsign", configured]);
            let before = head_oid(&dir);
            std::fs::write(
                dir.path().join("tracked.txt"),
                format!("{configured} {sign:?}\n"),
            )
            .unwrap();
            git_in(dir.path(), &["add", "tracked.txt"]);
            let result = GitWriter::commit_with_options(
                path,
                "chore: signing choice",
                false,
                SecretPolicy::Enforce,
                false,
                None,
                None,
                FixupMode::Standard,
                None,
                CommitOptions {
                    signoff: false,
                    sign,
                },
            );
            assert_eq!(result.is_ok(), head_oid(&dir) != before);
            result.is_ok()
        };
        assert!(!commit("true", None), "the configured default signs");
        assert!(commit("true", Some(false)), "asked not to sign");
        assert!(
            commit("false", None),
            "the configured default does not sign"
        );
        assert!(!commit("false", Some(true)), "asked to sign");
    }

    #[test]
    fn commit_fixup_amend_and_reword_modes_work_and_validate() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap();
        let target = write_commit(&dir, "feature.txt", "v1\n", "feat: original subject");

        // Reject fixup_mode when fixup_target is absent
        assert!(GitWriter::commit_with_options(
            path,
            "new msg",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            None,
            FixupMode::Amend,
            None,
            CommitOptions::default(),
        )
        .is_err());

        // Reject empty message for Amend and Reword
        for mode in [FixupMode::Amend, FixupMode::Reword] {
            let err = GitWriter::commit_with_options(
                path,
                "   ",
                false,
                SecretPolicy::Enforce,
                false,
                None,
                Some(&target),
                mode,
                None,
                CommitOptions::default(),
            )
            .expect_err("empty message must be rejected for fixup amend/reword");
            assert!(err.message().to_lowercase().contains("empty"));
        }

        // --fixup=reword:<oid> succeeds with ZERO staged files
        GitWriter::commit_with_options(
            path,
            "feat: reworded subject\n\n#12 Expanded details",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            FixupMode::Reword,
            None,
            CommitOptions::default(),
        )
        .expect("fixup=reword should succeed with zero staged files");
        let reword_msg = git_text(dir.path(), &["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(
            reword_msg.trim(),
            "amend! feat: original subject\n\nfeat: reworded subject\n\n#12 Expanded details"
        );

        // --fixup=amend:<oid> records staged diff and amend! message
        std::fs::write(dir.path().join("feature.txt"), "v2\n").unwrap();
        git_in(dir.path(), &["add", "feature.txt"]);
        GitWriter::commit_with_options(
            path,
            "feat: amended subject\n\nWith code changes",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            FixupMode::Amend,
            None,
            CommitOptions::default(),
        )
        .expect("fixup=amend should succeed with staged changes");
        let amend_msg = git_text(dir.path(), &["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(
            amend_msg.trim(),
            "amend! feat: original subject\n\nfeat: amended subject\n\nWith code changes"
        );
    }

    #[test]
    fn rebase_fixup_amend_replaces_target_message_and_folds_changes() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap();
        let base = write_commit(&dir, "base.txt", "base\n", "base commit");
        let target = write_commit(&dir, "feature.txt", "v1\n", "feat: original subject");

        // Create a fixup=amend! commit with staged diff + replacement message
        std::fs::write(dir.path().join("feature.txt"), "v2\n").unwrap();
        git_in(dir.path(), &["add", "feature.txt"]);
        GitWriter::commit_with_options(
            path,
            "feat: updated subject\n\nUpdated body",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            FixupMode::Amend,
            None,
            CommitOptions::default(),
        )
        .unwrap();
        let amend_oid = head_oid(&dir);

        // Create an empty fixup=reword! commit on top with zero staged files
        GitWriter::commit_with_options(
            path,
            "feat: final reworded subject\n\nFinal body",
            false,
            SecretPolicy::Enforce,
            false,
            None,
            Some(&target),
            FixupMode::Reword,
            None,
            CommitOptions::default(),
        )
        .unwrap();
        let reword_oid = head_oid(&dir);

        let outcome = GitWriter::execute_rebase_sequence(
            path,
            &base,
            &[
                RebaseStep {
                    commit_id: target.clone(),
                    action: RebaseActionKind::Pick,
                },
                RebaseStep {
                    commit_id: amend_oid,
                    action: RebaseActionKind::FixupAmend,
                },
                RebaseStep {
                    commit_id: reword_oid,
                    action: RebaseActionKind::FixupAmend,
                },
            ],
        )
        .expect("rebase with FixupAmend should succeed");
        assert_eq!(outcome.status, RebaseOutcomeStatus::Completed);

        let count = git_text(
            dir.path(),
            &["rev-list", "--count", &format!("{base}..HEAD")],
        )
        .unwrap()
        .trim()
        .to_string();
        assert_eq!(count, "1", "all fixup-amend steps fold into target");
        let final_msg = git_text(dir.path(), &["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(
            final_msg.trim(),
            "feat: final reworded subject\n\nFinal body"
        );
        let content = std::fs::read_to_string(dir.path().join("feature.txt")).unwrap();
        assert_eq!(
            content, "v2\n",
            "staged diff from fixup=amend! is preserved"
        );
    }

    #[test]
    fn rebase_fixup_amend_without_body_falls_back_to_preserving_target_message() {
        let dir = init_repo_with_commit();
        let path = dir.path().to_str().unwrap();
        let base = write_commit(&dir, "base.txt", "base\n", "base commit");
        let target = write_commit(&dir, "feature.txt", "v1\n", "feat: original subject");
        // Bodyless amend! commit (only header line, no replacement body)
        let bodyless = write_commit(&dir, "feature.txt", "v2\n", "amend! feat: original subject");

        let outcome = GitWriter::execute_rebase_sequence(
            path,
            &base,
            &[
                RebaseStep {
                    commit_id: target,
                    action: RebaseActionKind::Pick,
                },
                RebaseStep {
                    commit_id: bodyless,
                    action: RebaseActionKind::FixupAmend,
                },
            ],
        )
        .expect(
            "bodyless amend! commit must fall back safely instead of failing or emptying message",
        );
        assert_eq!(outcome.status, RebaseOutcomeStatus::Completed);
        let final_msg = git_text(dir.path(), &["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(final_msg.trim(), "feat: original subject");
        let content = std::fs::read_to_string(dir.path().join("feature.txt")).unwrap();
        assert_eq!(content, "v2\n");
    }

    #[test]
    fn rebase_update_refs_moves_stacked_branches_and_handles_fixup_and_drop() {
        let (dir, base, commits) = feature_ahead_of_main(4);
        let path = dir.path().to_str().unwrap();
        // Stacked branches:
        // - stack/b0 on commits[0] (will be Dropped first -> should move to base/onto)
        // - stack/b1 on commits[1] (Pick, followed by commits[2] Fixup -> should advance to amended commit)
        // - stack/b3 on commits[3] (Pick -> should move to new tip)
        crate::test_support::git_in(dir.path(), &["branch", "stack/b0", &commits[0]]);
        crate::test_support::git_in(dir.path(), &["branch", "stack/b1", &commits[1]]);
        crate::test_support::git_in(dir.path(), &["branch", "stack/b3", &commits[3]]);

        let steps = vec![
            RebaseStep {
                commit_id: commits[0].clone(),
                action: RebaseActionKind::Drop,
            },
            RebaseStep {
                commit_id: commits[1].clone(),
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: commits[2].clone(),
                action: RebaseActionKind::Fixup,
            },
            RebaseStep {
                commit_id: commits[3].clone(),
                action: RebaseActionKind::Pick,
            },
        ];

        GitWriter::execute_rebase_sequence_with_update_refs(path, &base, &steps, true)
            .expect("rebase with update_refs=true succeeds");

        let rev = |r: &str| {
            git_text(dir.path(), &["rev-parse", r])
                .unwrap()
                .trim()
                .to_string()
        };
        let new_tip = rev("feature");
        let new_b1 = rev("stack/b1");
        assert_eq!(
            rev("stack/b0"),
            base,
            "dropped first commit moves stacked branch to onto"
        );
        assert_eq!(
            rev("stack/b3"),
            new_tip,
            "stacked branch on final commit tracks replayed tip"
        );
        assert_eq!(
            rev("feature~1"),
            new_b1,
            "stacked branch on commit receiving Fixup advances to the amended commit"
        );
        assert_ne!(new_b1, commits[1], "replayed commit has a new OID");
    }

    #[test]
    fn rebase_update_refs_leaves_stacked_branches_unchanged_when_a_conflict_is_aborted() {
        let (dir, base, commits) = feature_ahead_of_main(2);
        let path = dir.path().to_str().unwrap();
        // Add a third commit that modifies f00.txt so reordering c2 before c0 conflicts
        let c2 = write_commit(&dir, "f00.txt", "conflicting edit\n", "edit f00");
        crate::test_support::git_in(dir.path(), &["branch", "stack/mid", &commits[0]]);
        let orig_mid = commits[0].clone();
        let orig_feature = head_oid(&dir);

        // Drop commits[0] and pick c2 (which edits f00.txt created in commits[0]) -> conflict!
        let steps = vec![
            RebaseStep {
                commit_id: commits[0].clone(),
                action: RebaseActionKind::Drop,
            },
            RebaseStep {
                commit_id: commits[1].clone(),
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: c2,
                action: RebaseActionKind::Pick,
            },
        ];

        let outcome =
            GitWriter::execute_rebase_sequence_with_update_refs(path, &base, &steps, true).unwrap();
        assert_eq!(outcome.status, RebaseOutcomeStatus::Paused);
        assert_eq!(
            rev(dir.path(), "stack/mid"),
            orig_mid,
            "stacked branch must not move while the rebase is stopped"
        );
        act(&dir, crate::engine::repo_op::OperationAction::Abort).unwrap();

        let mid_after = git_text(dir.path(), &["rev-parse", "stack/mid"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            mid_after, orig_mid,
            "stacked branch must remain untouched after an abort"
        );
        assert_eq!(head_oid(&dir), orig_feature, "feature branch restored");
    }

    #[test]
    fn rebase_update_refs_refuses_stacked_branch_checked_out_in_linked_worktree() {
        let (dir, base, commits) = feature_ahead_of_main(3);
        let path = dir.path().to_str().unwrap();
        crate::test_support::git_in(dir.path(), &["branch", "stack/wt", &commits[1]]);

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_dir = wt_parent.path().join("linked-wt");
        crate::test_support::git_in(
            dir.path(),
            &["worktree", "add", wt_dir.to_str().unwrap(), "stack/wt"],
        );

        let orig_head = head_oid(&dir);
        let steps = picks(&commits);
        let err = GitWriter::execute_rebase_sequence_with_update_refs(path, &base, &steps, true)
            .expect_err("must refuse when stacked branch is checked out in another worktree");
        assert!(
            err.message().contains("stack/wt") && err.message().contains("worktree"),
            "error should name the branch and worktree: {}",
            err.message()
        );
        assert_eq!(head_oid(&dir), orig_head, "HEAD must not have moved");
        let branch = git_text(dir.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(branch.trim(), "feature", "HEAD must not be detached");
    }

    /// Abbreviated oids and a branch name for `onto` resolve to the same
    /// range and are accepted.
    #[test]
    fn rebase_resolves_abbreviated_oids_and_a_branch_name_for_onto() {
        let (dir, _base, commits) = feature_ahead_of_main(5);
        let short: Vec<String> = commits.iter().map(|c| c[..12].to_string()).collect();

        GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), "main", &picks(&short))
            .expect("abbreviated oids naming the whole range are accepted");

        assert_eq!(commits_above(&dir, "main"), 5);
    }

    /// The plan check lists `onto..HEAD` once. A step spelled as one of the
    /// listed full ids is answered from that listing with no spawn; any other
    /// spelling is still resolved by `rev-parse`, and both give exactly the
    /// ids a per-step `rev-parse --verify <id>^{commit}` gives.
    #[test]
    fn rebase_plan_check_resolves_listed_full_ids_without_a_spawn_per_step() {
        let (dir, base, commits) = feature_ahead_of_main(6);
        let head = head_oid(&dir);
        let per_step = |ids: &[String]| -> Vec<String> {
            ids.iter()
                .map(|id| {
                    git_text(
                        dir.path(),
                        &[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("{id}^{{commit}}"),
                        ],
                    )
                    .unwrap()
                    .trim()
                    .to_string()
                })
                .collect()
        };
        let short: Vec<String> = commits.iter().map(|c| c[..10].to_string()).collect();
        let mut mixed = commits.clone();
        mixed[1] = short[1].clone();
        mixed[4] = short[4].clone();

        for (label, ids, rev_parses) in [
            ("full", &commits, 0),
            ("short", &short, commits.len()),
            ("mixed", &mixed, 2),
        ] {
            let (resolved, labels) = crate::engine::process::spawn_labels_during(|| {
                require_plan_covers_range(dir.path(), &base, &head, &picks(ids))
            });
            assert_eq!(resolved.unwrap(), per_step(ids), "{label}");
            assert_eq!(
                resolved_count(&labels, "git rev-parse"),
                rev_parses,
                "{label}: {labels:?}"
            );
            assert_eq!(resolved_count(&labels, "git log"), 1, "{label}: {labels:?}");
        }

        // A full id listed twice is still a duplicate.
        let mut twice = commits.clone();
        twice[5] = commits[0].clone();
        let err = require_plan_covers_range(dir.path(), &base, &head, &picks(&twice)).unwrap_err();
        assert!(
            err.message().contains("more than once"),
            "{}",
            err.message()
        );
        // The full id and its abbreviation of one commit are one step twice.
        let mut aliased = commits.clone();
        aliased[5] = short[0].clone();
        let err =
            require_plan_covers_range(dir.path(), &base, &head, &picks(&aliased)).unwrap_err();
        assert!(
            err.message().contains("more than once"),
            "{}",
            err.message()
        );
    }

    fn resolved_count(labels: &[String], label: &str) -> usize {
        labels.iter().filter(|l| l.as_str() == label).count()
    }

    #[test]
    fn rebase_refuses_a_duplicated_step() {
        let (dir, base, commits) = feature_ahead_of_main(4);
        let tip = head_oid(&dir);
        // Same length as the range, one commit twice and one missing.
        let mut same_length = picks(&commits);
        same_length[3].commit_id = commits[0].clone();
        // Every commit once, then one of them again.
        let mut longer = picks(&commits);
        longer.push(RebaseStep {
            commit_id: commits[1].clone(),
            action: RebaseActionKind::Drop,
        });

        for steps in [same_length, longer] {
            let result =
                GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps);
            assert!(
                result.is_err(),
                "a duplicated step was accepted: {result:?}"
            );
            assert_eq!(head_oid(&dir), tip, "HEAD must not move");
        }
    }

    /// A commit from another branch, standing in for one of the range.
    #[test]
    fn rebase_refuses_a_commit_that_is_not_in_the_range() {
        let (dir, base, commits) = feature_ahead_of_main(4);
        let tip = head_oid(&dir);
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "-b", "other", &base]);
        let foreign = write_commit(&dir, "other.txt", "x\n", "elsewhere");
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "feature"]);
        let mut steps = picks(&commits);
        steps[2].commit_id = foreign;

        let result =
            GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps);

        assert!(result.is_err(), "a foreign commit was accepted: {result:?}");
        assert_eq!(head_oid(&dir), tip, "HEAD must not move");
        assert!(!dir.path().join("other.txt").exists());
    }

    #[test]
    fn rebase_refuses_when_the_range_is_empty() {
        let (dir, _base, commits) = feature_ahead_of_main(3);
        let tip = head_oid(&dir);

        let result = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &tip,
            &picks(&commits[2..]),
        );

        assert!(result.is_err(), "an empty range was accepted: {result:?}");
        assert_eq!(head_oid(&dir), tip);
    }

    /// A list of single commits cannot carry a merge commit, so a range
    /// holding one is refused before any state is touched.
    #[test]
    fn rebase_refuses_a_range_that_holds_a_merge_commit() {
        let (dir, base, commits) = feature_ahead_of_main(2);
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "-b", "side", &base]);
        write_commit(&dir, "side.txt", "s\n", "side work");
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "feature"]);
        crate::test_support::git_in(
            dir.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge side",
                "side",
            ],
        );
        let tip = head_oid(&dir);
        let range = git_text(
            dir.path(),
            &["rev-list", "--reverse", &format!("{base}..HEAD")],
        )
        .unwrap();
        let steps = picks(&range.lines().map(str::to_string).collect::<Vec<_>>());
        assert!(steps.len() > commits.len(), "the range holds the merge too");

        let err = GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
            .expect_err("a merge commit in the range must be refused");

        assert!(err.message().contains("merge"), "{}", err.message());
        assert_eq!(head_oid(&dir), tip, "HEAD must not move");
        let branch = git_text(dir.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(branch.trim(), "feature");
    }

    #[test]
    fn list_rebase_commits_returns_linear_ranges_oldest_first() {
        for count in [0usize, 1, 5, 20] {
            let (dir, base, expected_oids) = feature_ahead_of_main(count);
            let listed = list_rebase_commits(dir.path().to_str().unwrap(), "main")
                .expect("linear range should succeed");
            assert_eq!(listed.len(), count, "expected {count} commits");
            let actual_oids: Vec<String> = listed.iter().map(|c| c.id.clone()).collect();
            assert_eq!(actual_oids, expected_oids, "oldest-first order for {count}");
            for (i, commit) in listed.iter().enumerate() {
                assert_eq!(commit.summary, format!("feature {i:02}"));
            }

            // Shared helper called with explicit OID matches branch-name listing.
            let head = head_oid(&dir);
            let direct = read_rebase_range(dir.path(), &base, &head)
                .expect("read_rebase_range should match");
            assert_eq!(direct, listed);
        }
    }

    #[test]
    fn list_rebase_commits_refuses_merge_commit_in_range() {
        let (dir, base, _commits) = feature_ahead_of_main(2);
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "-b", "side", &base]);
        write_commit(&dir, "side.txt", "s\n", "side work");
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "feature"]);
        crate::test_support::git_in(
            dir.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge side",
                "side",
            ],
        );

        let err = list_rebase_commits(dir.path().to_str().unwrap(), &base)
            .expect_err("a merge commit in onto..HEAD must be refused");
        assert!(err.message().contains("merge"), "{}", err.message());
    }

    #[test]
    fn list_rebase_commits_refuses_range_exceeding_max_replay_commits() {
        let (dir, base, _commits) = feature_ahead_of_main(MAX_REPLAY_COMMITS + 1);
        let err = list_rebase_commits(dir.path().to_str().unwrap(), &base)
            .expect_err("a range exceeding MAX_REPLAY_COMMITS must be refused");
        assert!(
            err.message().contains(&MAX_REPLAY_COMMITS.to_string()),
            "{}",
            err.message()
        );
    }

    #[test]
    fn list_rebase_commits_rejects_invalid_and_unknown_revisions() {
        let (dir, _base, _commits) = feature_ahead_of_main(2);
        let repo = dir.path().to_str().unwrap();

        assert!(
            list_rebase_commits(repo, "does-not-exist-branch").is_err(),
            "unknown revision must fail"
        );
        assert!(
            list_rebase_commits(repo, "--all").is_err(),
            "option-like revision must be rejected by validate_oid_or_revision"
        );
        assert!(
            list_rebase_commits(repo, "main..HEAD").is_err(),
            "range syntax must be rejected by validate_oid_or_revision"
        );
    }

    #[test]
    fn rebase_rejects_squash_or_fixup_as_the_first_step() {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "a.txt", "a\n", "base commit");
        let c_a = write_commit(&dir, "b.txt", "b\n", "commit A");
        let squash_err = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[RebaseStep {
                commit_id: c_a.clone(),
                action: RebaseActionKind::Squash,
            }],
        )
        .expect_err("first-step squash must be refused");
        assert!(
            squash_err.message().to_lowercase().contains("squash"),
            "error must name squash, got: {squash_err}",
            squash_err = squash_err.message()
        );
        let fixup_err = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[RebaseStep {
                commit_id: c_a,
                action: RebaseActionKind::Fixup,
            }],
        )
        .expect_err("first-step fixup must be refused");
        assert!(
            fixup_err.message().to_lowercase().contains("fixup"),
            "error must name fixup, got: {fixup_err}",
            fixup_err = fixup_err.message()
        );
        assert_eq!(head_message(&dir), "commit A", "HEAD must be untouched");
    }

    /// A squash/fixup folds into the nearest kept commit before it. Dropping
    /// every commit ahead of it leaves only the onto commit, which git refuses
    /// to squash into ("cannot 'squash' without a previous commit") and which
    /// this engine would otherwise amend, rewriting the base's tip.
    #[test]
    fn rebase_refuses_squash_or_fixup_with_no_kept_commit_before_it() {
        for (leading, action_name) in [
            (vec![RebaseActionKind::Drop], "squash"),
            (vec![RebaseActionKind::Drop], "fixup"),
            (
                vec![RebaseActionKind::Drop, RebaseActionKind::Drop],
                "squash",
            ),
        ] {
            let dir = init_repo_with_commit();
            let base = write_commit(&dir, "a.txt", "a\n", "base commit");
            let mut steps = Vec::new();
            for (i, action) in leading.iter().enumerate() {
                let id = write_commit(&dir, &format!("d{i}.txt"), "d\n", &format!("dropped {i}"));
                steps.push(RebaseStep {
                    commit_id: id,
                    action: match action {
                        RebaseActionKind::Drop => RebaseActionKind::Drop,
                        _ => unreachable!("only Drop leads these plans"),
                    },
                });
            }
            let last = write_commit(&dir, "z.txt", "z\n", "folded");
            steps.push(RebaseStep {
                commit_id: last,
                action: if action_name == "squash" {
                    RebaseActionKind::Squash
                } else {
                    RebaseActionKind::Fixup
                },
            });
            let head_before = head_oid(&dir);
            let err =
                GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
                    .expect_err("a squash with every earlier step dropped must be refused");
            assert!(
                err.message().to_lowercase().contains(action_name),
                "error must name {action_name}, got: {err}",
                err = err.message()
            );
            assert_eq!(head_oid(&dir), head_before, "HEAD must not move");
            let branch = git_text(dir.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
            assert_eq!(branch.trim(), "main", "HEAD must stay on its branch");
        }
    }

    #[test]
    fn rebase_still_squashes_into_a_pick_across_a_drop() {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "a.txt", "a\n", "base commit");
        let c_a = write_commit(&dir, "b.txt", "b\n", "kept A");
        let c_b = write_commit(&dir, "d.txt", "d\n", "dropped B");
        let c_c = write_commit(&dir, "c.txt", "c\n", "folded C");
        let steps = vec![
            RebaseStep {
                commit_id: c_a,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: c_b,
                action: RebaseActionKind::Drop,
            },
            RebaseStep {
                commit_id: c_c,
                action: RebaseActionKind::Squash,
            },
        ];
        GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
            .expect("pick, drop, squash folds into the pick");
        assert_eq!(head_message(&dir), "kept A");
        let count = git_text(
            dir.path(),
            &["rev-list", "--count", &format!("{base}..HEAD")],
        )
        .unwrap();
        assert_eq!(count.trim(), "1", "one commit above the base");
        assert!(dir.path().join("c.txt").exists());
        assert!(!dir.path().join("d.txt").exists());
    }

    fn rev(dir: &Path, name: &str) -> String {
        git_text(dir, &["rev-parse", name])
            .unwrap()
            .trim()
            .to_string()
    }

    fn step(commit_id: &str, action: RebaseActionKind) -> RebaseStep {
        RebaseStep {
            commit_id: commit_id.to_string(),
            action,
        }
    }

    /// `feature` with "one" and "two" both editing `shared.txt`, then a commit
    /// that touches nothing they do. Picking "two" first conflicts.
    fn feature_that_conflicts_when_reordered() -> (tempfile::TempDir, String, [String; 3]) {
        let dir = init_repo_with_commit();
        let base = write_commit(&dir, "shared.txt", "zero\n", "base commit");
        crate::test_support::git_in(dir.path(), &["checkout", "-q", "-b", "feature"]);
        let one = write_commit(&dir, "shared.txt", "one\n", "one");
        let two = write_commit(&dir, "shared.txt", "two\n", "two");
        let three = write_commit(&dir, "other.txt", "three\n", "three\n\nits body");
        (dir, base, [one, two, three])
    }

    fn act(
        dir: &tempfile::TempDir,
        action: crate::engine::repo_op::OperationAction,
    ) -> Result<String, CommandError> {
        crate::engine::repo_op::run_action_with(dir.path().to_str().unwrap(), action, |_| Ok(()))
            .map(|(_, output)| output)
    }

    fn subjects(dir: &tempfile::TempDir, range: &str) -> Vec<String> {
        git_text(dir.path(), &["log", "--reverse", "--format=%s", range])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn parked(dir: &tempfile::TempDir) -> Option<crate::engine::repo_op::RepoOperation> {
        crate::engine::repo_op::detect(&dir.path().canonicalize().unwrap()).unwrap()
    }

    #[test]
    fn a_rebase_parks_on_a_conflict_and_continues_with_the_rest_of_the_plan() {
        use crate::engine::repo_op::{OperationAction, PauseReason};
        let (dir, base, [one, two, three]) = feature_that_conflicts_when_reordered();
        let tip = head_oid(&dir);

        let outcome = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[
                step(&two, RebaseActionKind::Pick),
                step(&one, RebaseActionKind::Drop),
                step(&three, RebaseActionKind::Reword("third".into())),
            ],
        )
        .expect("a conflict is a stop, not a failure");

        assert_eq!(outcome.status, RebaseOutcomeStatus::Paused);
        assert_eq!(outcome.detail, None, "the conflict says it all");
        let stopped = outcome.operation.expect("what it is stopped in");
        assert_eq!(stopped.pause_reason, Some(PauseReason::Conflict));
        assert_eq!(stopped.conflicted_paths, ["shared.txt"]);
        assert_eq!(stopped.head_ref.as_deref(), Some("feature"));
        assert_eq!(rev(dir.path(), "feature"), tip, "the branch has not moved");
        assert!(
            !dir.path().join(".git/gitpulse/rebase-todo").exists(),
            "the steps are git's own by now"
        );

        std::fs::write(dir.path().join("shared.txt"), "resolved\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "shared.txt"]);
        assert_eq!(
            parked(&dir).unwrap().pause_reason,
            None,
            "a resolved conflict is not an edit stop"
        );
        act(&dir, OperationAction::Continue).expect("the rest of the plan runs");

        assert_eq!(parked(&dir), None);
        assert_eq!(
            subjects(&dir, &format!("{base}..feature")),
            ["two", "third"]
        );
        assert_eq!(
            head_message(&dir),
            "third\n\nits body",
            "a message planned before the stop is still written after it"
        );
        let branch = git_text(dir.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(branch.trim(), "feature");
    }

    #[test]
    fn a_parked_rebase_can_be_aborted_or_skipped() {
        use crate::engine::repo_op::OperationAction;
        for action in [OperationAction::Abort, OperationAction::Skip] {
            let (dir, base, [one, two, three]) = feature_that_conflicts_when_reordered();
            let tip = head_oid(&dir);
            let outcome = GitWriter::execute_rebase_sequence(
                dir.path().to_str().unwrap(),
                &base,
                &[
                    step(&two, RebaseActionKind::Pick),
                    step(&one, RebaseActionKind::Drop),
                    step(&three, RebaseActionKind::Pick),
                ],
            )
            .unwrap();
            assert_eq!(outcome.status, RebaseOutcomeStatus::Paused);

            act(&dir, action).unwrap();

            assert_eq!(parked(&dir), None, "{action:?}");
            if action == OperationAction::Abort {
                assert_eq!(rev(dir.path(), "feature"), tip);
                assert_eq!(head_oid(&dir), tip);
            } else {
                assert_eq!(subjects(&dir, &format!("{base}..feature")), ["three"]);
            }
        }
    }

    /// The branch on the commit that is amended goes to the amended commit.
    #[test]
    fn an_edit_step_stops_at_its_commit_so_it_can_be_amended() {
        use crate::engine::repo_op::{OperationAction, PauseReason};
        let (dir, base, commits) = feature_ahead_of_main(3);
        crate::test_support::git_in(dir.path(), &["branch", "stack/mid", &commits[1]]);
        let mut steps = picks(&commits);
        steps[1].action = RebaseActionKind::Edit;

        let outcome = GitWriter::execute_rebase_sequence_with_update_refs(
            dir.path().to_str().unwrap(),
            &base,
            &steps,
            true,
        )
        .unwrap();

        assert_eq!(outcome.status, RebaseOutcomeStatus::Paused);
        let stopped = outcome.operation.unwrap();
        assert_eq!(stopped.pause_reason, Some(PauseReason::Edit));
        assert_eq!(stopped.conflicted_total, 0);
        assert!(stopped.allows(OperationAction::Continue));
        assert_eq!(head_message(&dir), "feature 01");
        assert!(!dir.path().join("f02.txt").exists(), "stopped before it");
        assert_eq!(rev(dir.path(), "stack/mid"), commits[1], "moved at the end");

        // A second rebase is told why it cannot start, and leaves this one be.
        let refused =
            GitWriter::execute_rebase_sequence(dir.path().to_str().unwrap(), &base, &steps)
                .expect_err("a rebase is under way");
        assert!(
            refused.message().contains("rebase is in progress"),
            "{}",
            refused.message()
        );

        crate::test_support::git_in(dir.path(), &["commit", "-q", "--amend", "-m", "amended"]);
        act(&dir, OperationAction::Continue).unwrap();

        assert_eq!(parked(&dir), None);
        assert_eq!(
            subjects(&dir, &format!("{base}..feature")),
            ["feature 00", "amended", "feature 02"]
        );
        assert_eq!(rev(dir.path(), "stack/mid"), rev(dir.path(), "feature~1"));
    }

    /// Waylode plans no `exec`, but tells one that failed from a conflict.
    #[test]
    fn a_rebase_stopped_by_a_failed_command_says_so() {
        use crate::engine::repo_op::PauseReason;
        let (dir, base, _commits) = feature_ahead_of_main(1);
        let run = git_captured(dir.path(), &["rebase", "--exec", "false", &base]).unwrap();
        assert!(!run.success);
        assert_eq!(
            parked(&dir).unwrap().pause_reason,
            Some(PauseReason::ExecFailed)
        );
    }

    /// A reworded commit keeps its author and date, and a line git's editor
    /// would drop as a comment.
    #[test]
    fn a_reword_keeps_the_author_and_lines_that_look_like_comments() {
        let (dir, base, commits) = feature_ahead_of_main(1);
        crate::test_support::git_in(
            dir.path(),
            &[
                "commit",
                "-q",
                "--amend",
                "--cleanup=verbatim",
                "--author=Ada L <ada@example.test>",
                "--date=1000000000 +0100",
                "-m",
                "old\n\n#12 is fixed\n",
            ],
        );
        let target = head_oid(&dir);
        assert_ne!(target, commits[0]);

        GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[step(&target, RebaseActionKind::Reword("new".into()))],
        )
        .unwrap();

        assert_eq!(head_message(&dir), "new\n\n#12 is fixed");
        let author = git_text(
            dir.path(),
            &["log", "-1", "--date=raw", "--format=%an <%ae> %ad"],
        )
        .unwrap();
        assert_eq!(author.trim(), "Ada L <ada@example.test> 1000000000 +0100");
    }

    #[cfg(unix)]
    #[test]
    fn a_reword_its_hook_refuses_is_parked_with_what_the_hook_said() {
        let (dir, base, commits) = feature_ahead_of_main(1);
        install_hook(
            dir.path(),
            "commit-msg",
            "echo 'no ticket number' >&2\nexit 1",
        );

        let outcome = GitWriter::execute_rebase_sequence(
            dir.path().to_str().unwrap(),
            &base,
            &[step(&commits[0], RebaseActionKind::Reword("new".into()))],
        )
        .unwrap();

        assert_eq!(outcome.status, RebaseOutcomeStatus::Paused);
        let said = outcome.detail.expect("why it stopped");
        assert!(said.contains("no ticket number"), "{said}");
        assert!(
            !said.contains("Rebasing ("),
            "progress is no reason: {said}"
        );
    }

    #[test]
    fn tidy_message_is_what_git_commit_m_would_record() {
        assert_eq!(
            tidy_message("\n\nsubject  \n\n\n\nbody\t\n\n"),
            "subject\n\nbody\n"
        );
        assert_eq!(tidy_message(" \n\n"), "");
        assert_eq!(tidy_message("  indented\n"), "  indented\n");
    }

    /// Failed cleanup must identify retained data without claiming removal.
    #[test]
    fn a_failed_cleanup_is_never_reported_as_a_removal() {
        let leftover = Path::new("/repos/.gitpulse-clone-test");

        let removed = partial_clone_message("timeout", leftover, Ok(()));
        assert!(
            removed.contains("removed this attempt's staging directory"),
            "{removed}"
        );
        assert!(removed.contains("/repos/.gitpulse-clone-test"), "{removed}");

        let kept = partial_clone_message(
            "timeout",
            leftover,
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            )),
        );
        assert!(
            !kept.contains("removed this attempt"),
            "a failed removal must not claim to have removed anything: {kept}"
        );
        assert!(kept.contains("could not be removed"), "{kept}");
        assert!(kept.contains("denied"), "the reason must survive: {kept}");
        assert!(
            kept.contains("retained for manual recovery"),
            "the consequence must be stated, not left to be discovered: {kept}"
        );

        // Both branches keep the primary failure; the cleanup is the footnote.
        for message in [&removed, &kept] {
            assert!(message.contains("clone failed (timeout)"), "{message}");
        }
    }

    #[test]
    fn unpublished_push_plans_set_upstream_to_origin() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap();
        assert_eq!(
            argv,
            vec!["push", "-u", "origin", "main"],
            "an unpublished branch must be judged as the -u that will run, not a bare git push"
        );
    }

    #[test]
    fn unpublished_force_push_keeps_lease_and_sets_upstream() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, true).unwrap();
        assert_eq!(
            argv,
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "-u",
                "origin",
                "main"
            ]
        );
    }

    #[test]
    fn push_with_upstream_stays_a_bare_push() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        GitWriter::push(&repo_path(&repo), None, None, false).expect("first push publishes");
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap();
        assert_eq!(argv, vec!["push"]);
    }

    #[test]
    fn explicit_remote_and_branch_do_not_invent_set_upstream() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let argv =
            GitWriter::plan_push(&repo_path(&repo), Some("origin"), Some("main"), false).unwrap();
        assert_eq!(argv, vec!["push", "origin", "main"]);
    }

    #[test]
    fn unpublished_push_uses_the_only_remote_even_when_it_is_not_origin() {
        let remote = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "company", remote.path().to_str().unwrap()],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "company", "main"]);
    }

    #[test]
    fn unpublished_push_prefers_checkout_default_remote_when_named() {
        let alpha = init_bare();
        let beta = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "alpha", alpha.path().to_str().unwrap()],
        );
        git_in(
            repo.path(),
            &["remote", "add", "beta", beta.path().to_str().unwrap()],
        );
        git_in(repo.path(), &["config", "checkout.defaultRemote", "beta"]);
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "beta", "main"]);
    }

    #[test]
    fn unpublished_push_prefers_origin_when_several_remotes_are_unconfigured() {
        let origin = init_bare();
        let other = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(
            repo.path(),
            &["remote", "add", "other", other.path().to_str().unwrap()],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "origin", "main"]);
    }

    #[test]
    fn unpublished_push_refuses_to_invent_a_remote_when_none_exist() {
        let repo = init_repo_with_commit();
        let err = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap_err();
        assert!(
            err.contains("no remotes"),
            "must not fall through to git's no-upstream fatal, got: {err}",
            err = err.message()
        );
        assert!(!err.message().to_lowercase().contains("set-upstream"));
    }

    #[test]
    fn unpublished_push_refuses_when_remotes_are_ambiguous() {
        let alpha = init_bare();
        let beta = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "alpha", alpha.path().to_str().unwrap()],
        );
        git_in(
            repo.path(),
            &["remote", "add", "beta", beta.path().to_str().unwrap()],
        );
        let err = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap_err();
        assert!(
            err.contains("cannot choose among remotes"),
            "got: {err}",
            err = err.message()
        );
        assert!(err.contains("alpha"));
        assert!(err.contains("beta"));
    }

    #[test]
    fn unpublished_push_refuses_detached_head() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(repo.path(), &["checkout", "--detach"]);
        let err = GitWriter::plan_push(&repo_path(&repo), None, None, false).unwrap_err();
        assert!(
            err.contains("HEAD is detached"),
            "got: {err}",
            err = err.message()
        );
    }

    #[test]
    fn unpublished_push_sets_upstream_on_a_local_origin() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        GitWriter::push(&repo_path(&repo), None, None, false).expect("publish");
        let tracking = git_text(
            repo.path(),
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
        .expect("upstream");
        assert_eq!(tracking.trim(), "origin/main");
    }

    /// A second repository that is NOT a configured remote, holding a commit so
    /// a fetch from it would visibly succeed.
    fn unconfigured_repo_with_commit() -> tempfile::TempDir {
        let other = init_repo_with_commit();
        git_in(other.path(), &["tag", "v-other"]);
        other
    }

    #[test]
    fn network_operations_refuse_a_path_or_unconfigured_name_before_spawning_git() {
        let other = unconfigured_repo_with_commit();
        let other_path = other.path().to_str().unwrap().to_string();
        let repo = init_repo_with_commit();
        git_in(repo.path(), &["tag", "v1"]);
        // A relative path that passes validate_ref_name and that git would
        // happily treat as a repository: a sibling directory of the work tree.
        git_in(repo.path(), &["init", "-q", "--bare", "inner-remote.git"]);
        let path = repo_path(&repo);
        let before = refs_snapshot(repo.path());
        let other_before = refs_snapshot(other.path());

        for target in [other_path.as_str(), "inner-remote.git", "not-a-remote"] {
            // Spawns of fetch/pull/push fail loudly here, so an Err that names
            // the target and is not a spawn failure proves git never ran it.
            let forced = |arg: &str, body: &dyn Fn() -> Result<String, CommandError>| {
                crate::engine::process::with_forced_spawn_failure_of(arg, body)
            };
            let results: Vec<(&str, Result<String, CommandError>)> = vec![
                (
                    "fetch",
                    forced("fetch", &|| GitWriter::fetch(&path, Some(target))),
                ),
                (
                    "pull",
                    forced("pull", &|| {
                        GitWriter::pull(&path, Some(target), Some("main"), PullOptions::default())
                    }),
                ),
                (
                    "push",
                    forced("push", &|| {
                        GitWriter::push(&path, Some(target), Some("main"), false)
                    }),
                ),
                (
                    "push remote only",
                    forced("push", &|| {
                        GitWriter::push(&path, Some(target), None, false)
                    }),
                ),
                (
                    "push_tag",
                    forced("push", &|| GitWriter::push_tag(&path, target, "v1")),
                ),
                (
                    "delete_remote_tag",
                    forced("push", &|| {
                        GitWriter::delete_remote_tag(&path, target, "v1")
                    }),
                ),
            ];
            for (what, result) in results {
                let err = result.expect_err(what);
                // The refusal names the remote Debug-quoted, so a path's
                // backslashes are doubled on Windows.
                assert!(
                    err.contains(&format!("{target:?}")) && err.contains("not a configured remote"),
                    "{what} {target}: {err}",
                    err = err.message()
                );
            }
        }
        assert_eq!(refs_snapshot(repo.path()), before);
        assert_eq!(refs_snapshot(other.path()), other_before);
    }

    #[test]
    fn delete_remote_tag_argv_validates_remote_and_tag() {
        assert_eq!(
            GitWriter::delete_remote_tag_argv("origin", "v1.2.3").unwrap(),
            vec!["git", "push", "origin", "--delete", "refs/tags/v1.2.3"]
        );
        for (remote, tag) in [
            ("origin", "refs/heads/v1"),
            ("origin", "-f"),
            ("origin", ""),
            ("-origin", "v1"),
        ] {
            assert!(
                GitWriter::delete_remote_tag_argv(remote, tag).is_err(),
                "{remote:?} {tag:?}"
            );
        }
    }

    /// The remote also holds a branch named like the tag, and the local tag
    /// exists: only the remote's tag goes.
    #[test]
    fn delete_remote_tag_removes_only_the_remote_tag() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(repo.path(), &["tag", "v1"]);
        git_in(
            repo.path(),
            &["push", "-q", "origin", "HEAD:refs/heads/v1", "refs/tags/v1"],
        );
        let refs = |dir: &std::path::Path| {
            git_stdout(dir, &["for-each-ref", "--format=%(refname)"])
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert!(refs(origin.path()).contains(&"refs/tags/v1".to_string()));

        GitWriter::delete_remote_tag(&repo_path(&repo), "origin", "v1").expect("delete remote tag");

        assert_eq!(refs(origin.path()), vec!["refs/heads/v1".to_string()]);
        assert!(refs(repo.path()).contains(&"refs/tags/v1".to_string()));
    }

    #[test]
    fn a_configured_remote_whose_name_contains_a_slash_still_works() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &[
                "remote",
                "add",
                "team/fork",
                origin.path().to_str().unwrap(),
            ],
        );
        GitWriter::fetch(&repo_path(&repo), Some("team/fork")).expect("fetch from team/fork");
        let argv = GitWriter::plan_push(&repo_path(&repo), Some("team/fork"), Some("main"), false)
            .unwrap();
        assert_eq!(argv, vec!["push", "team/fork", "main"]);
        GitWriter::push(&repo_path(&repo), Some("team/fork"), Some("main"), false)
            .expect("push to team/fork");
        git_in(repo.path(), &["tag", "v1"]);
        GitWriter::push_tag(&repo_path(&repo), "team/fork", "v1").expect("push tag to team/fork");
    }

    #[test]
    fn a_branch_without_a_remote_is_planned_against_a_resolved_configured_remote() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("main"), false).unwrap();
        assert_eq!(
            argv,
            vec!["push", "-u", "origin", "main"],
            "the branch must never be the lone word git reads as the repository"
        );
    }

    #[test]
    fn push_planned_refuses_an_unconfigured_repository_slot_but_allows_flags_and_remotes() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let args: Vec<String> = [
            "push",
            "--force-with-lease",
            "--force-if-includes",
            "-u",
            "elsewhere",
            "main",
        ]
        .map(String::from)
        .to_vec();
        let err = GitWriter::push_planned(&repo_path(&repo), &args).unwrap_err();
        assert!(
            err.contains("elsewhere") && err.contains("not a configured remote"),
            "{err}",
            err = err.message()
        );
        let ok: Vec<String> = ["push", "origin", "main"].map(String::from).to_vec();
        GitWriter::push_planned(&repo_path(&repo), &ok).expect("a configured remote pushes");
    }

    #[test]
    fn push_planned_refuses_an_unconfigured_repository_slot_alone() {
        let repo = init_repo_with_commit();
        let err = GitWriter::push_planned(&repo_path(&repo), &["push".into(), "victim.git".into()])
            .unwrap_err();
        assert!(err.contains("victim.git"), "{err}", err = err.message());
    }

    /// A repository with `origin` (the default remote) and `team`, neither
    /// fetched, on `main`. The bare repositories are returned so they outlive
    /// the test body.
    fn two_remote_repo() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
        let origin = init_bare();
        let team = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(
            repo.path(),
            &["remote", "add", "team", team.path().to_str().unwrap()],
        );
        (repo, origin, team)
    }

    const FORCE_PAIR: [&str; 2] = ["--force-with-lease", "--force-if-includes"];

    fn plan_plain_and_forced(repo: &tempfile::TempDir) -> [Result<Vec<String>, CommandError>; 2] {
        [false, true].map(|force| GitWriter::plan_push(&repo_path(repo), None, None, force))
    }

    #[test]
    fn a_configured_upstream_whose_tracking_ref_is_missing_stays_a_plain_push() {
        let (repo, _origin, _team) = two_remote_repo();
        // Configured, never fetched: `@{upstream}` cannot resolve, the
        // configuration still names `team` as the destination.
        git_in(repo.path(), &["config", "branch.main.remote", "team"]);
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        let [plain, forced] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push"]);
        // Forced, it names what the configuration says it rewrites.
        let mut expected = vec!["push".to_string()];
        expected.extend(FORCE_PAIR.map(String::from));
        expected.extend(["team".to_string(), "main".to_string()]);
        assert_eq!(forced.unwrap(), expected);
    }

    #[test]
    fn an_upstream_naming_a_remote_that_no_longer_exists_is_never_replaced_by_the_default() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["config", "branch.main.remote", "gone"]);
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        for planned in plan_plain_and_forced(&repo) {
            let argv = planned.unwrap();
            assert!(!argv.iter().any(|arg| arg == "-u"), "{argv:?}");
            assert!(!argv.iter().any(|arg| arg == "origin"), "{argv:?}");
        }
    }

    #[test]
    fn a_local_upstream_stays_a_plain_push() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["branch", "base"]);
        git_in(repo.path(), &["config", "branch.main.remote", "."]);
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/base"],
        );
        let [plain, _] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push"]);
    }

    #[test]
    fn a_branch_with_no_upstream_still_plans_set_upstream_to_the_default_remote() {
        let (repo, _origin, _team) = two_remote_repo();
        let [plain, forced] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push", "-u", "origin", "main"]);
        assert_eq!(
            forced.unwrap(),
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "-u",
                "origin",
                "main"
            ]
        );
    }

    #[test]
    fn a_healthy_upstream_on_a_non_default_remote_is_a_plain_push() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["push", "-q", "-u", "team", "main"]);
        let [plain, forced] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push"]);
        assert!(!forced.unwrap().iter().any(|arg| arg == "-u"));
    }

    #[test]
    fn a_half_configured_upstream_is_refused_and_never_replaced_by_the_default_remote() {
        // (remote, merge) as configured; `None` leaves the key unset.
        let cases: [(Option<&str>, Option<&str>); 8] = [
            (Some("team"), None),
            (None, Some("refs/heads/main")),
            (Some(""), Some("refs/heads/main")),
            (Some("team"), Some("")),
            (Some("  "), Some("refs/heads/main")),
            (Some("team"), Some("  ")),
            (Some(""), Some("")),
            (Some(""), None),
        ];
        for (remote, merge) in cases {
            let (repo, _origin, _team) = two_remote_repo();
            if let Some(remote) = remote {
                git_in(repo.path(), &["config", "branch.main.remote", remote]);
            }
            if let Some(merge) = merge {
                git_in(repo.path(), &["config", "branch.main.merge", merge]);
            }
            for planned in plan_plain_and_forced(&repo) {
                let err = planned.unwrap_err();
                assert!(
                    err.contains("upstream"),
                    "{remote:?}/{merge:?}: {err}",
                    err = err.message()
                );
            }
        }
    }

    #[test]
    fn a_branch_name_with_slashes_plans_by_its_own_upstream_configuration() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["checkout", "-q", "-b", "feat/x/y"]);
        let [plain, _] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push", "-u", "origin", "feat/x/y"]);
        git_in(repo.path(), &["config", "branch.feat/x/y.remote", "team"]);
        git_in(
            repo.path(),
            &["config", "branch.feat/x/y.merge", "refs/heads/feat/x/y"],
        );
        let [plain, _] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push"]);
    }

    #[test]
    fn a_flag_shaped_configuration_value_never_reaches_the_planned_argv() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["config", "branch.main.remote", "--mirror"]);
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        let [plain, _] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push"]);
        // A default-remote setting that names no configured remote is not a
        // destination; the unpublished path still resolves `origin`.
        let (repo, _origin, _team) = two_remote_repo();
        git_in(
            repo.path(),
            &["config", "checkout.defaultRemote", "--mirror"],
        );
        let [plain, _] = plan_plain_and_forced(&repo);
        assert_eq!(plain.unwrap(), vec!["push", "-u", "origin", "main"]);
    }

    #[test]
    fn a_detached_head_keeps_the_detached_refusal_whatever_the_branch_configuration_says() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["config", "branch.main.remote", "team"]);
        git_in(repo.path(), &["checkout", "-q", "--detach"]);
        for planned in plan_plain_and_forced(&repo) {
            let err = planned.unwrap_err();
            assert!(
                err.contains("HEAD is detached"),
                "{err}",
                err = err.message()
            );
        }
    }

    #[test]
    fn an_unreadable_configuration_plans_nothing() {
        let (repo, _origin, _team) = two_remote_repo();
        let config = repo.path().join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[branch \"main\"]\n\tremote = team\n\tmerge = refs/heads/main\n[bad\n");
        std::fs::write(&config, text).unwrap();
        for planned in plan_plain_and_forced(&repo) {
            let err = planned.unwrap_err();
            assert!(!err.message().is_empty());
        }
    }

    #[test]
    fn a_config_read_separates_unset_from_empty_from_failed() {
        let run = |code: i32, out: &str, err: &str, cancelled: bool| BoundedRun {
            stdout: out.as_bytes().to_vec(),
            stderr: err.as_bytes().to_vec(),
            success: code == 0,
            status_code: code,
            signal: None,
            incomplete: None,
            stderr_incomplete: None,
            cancelled,
        };
        let key = "branch.main.remote";
        assert_eq!(
            config_get_outcome(key, run(0, "team\n", "", false)).unwrap(),
            Some("team".into())
        );
        assert_eq!(
            config_get_outcome(key, run(0, "\n", "", false)).unwrap(),
            Some(String::new())
        );
        assert_eq!(
            config_get_outcome(key, run(1, "", "", false)).unwrap(),
            None
        );
        for failed in [
            run(1, "", "error: invalid key: branch.main.re mote\n", false),
            run(128, "", "fatal: bad config line 3\n", false),
            run(139, "", "", false),
            run(0, "team\n", "", true),
        ] {
            assert!(config_get_outcome(key, failed).is_err());
        }
    }

    #[test]
    fn an_upstream_read_that_cannot_run_is_undetermined_not_unconfigured() {
        let missing = tempfile::TempDir::new().unwrap();
        let err = branch_upstream(&missing.path().join("absent"), "main").unwrap_err();
        assert!(
            err.contains(PUSH_UPSTREAM_UNKNOWN),
            "{err}",
            err = err.message()
        );
        let (repo, _origin, _team) = two_remote_repo();
        assert_eq!(
            branch_upstream(repo.path(), "main").unwrap(),
            BranchUpstream::Unconfigured
        );
        git_in(repo.path(), &["config", "branch.main.remote", "team"]);
        let err = branch_upstream(repo.path(), "main").unwrap_err();
        assert!(
            err.contains("partly configured"),
            "{err}",
            err = err.message()
        );
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        assert_eq!(
            branch_upstream(repo.path(), "main").unwrap(),
            BranchUpstream::Configured
        );
    }

    #[test]
    fn a_branch_named_alone_resolves_the_remote_its_own_configuration_names() {
        let (repo, _origin, _team) = two_remote_repo();
        // `main` is checked out and pushes to the same place.
        git_in(repo.path(), &["config", "branch.main.remote", "origin"]);
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("feat"), false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "origin", "feat"]);

        // A remote of its own without a branch to track is left as it is, and
        // an upstream that is already configured is kept.
        git_in(repo.path(), &["config", "branch.feat.remote", "team"]);
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("feat"), false).unwrap();
        assert_eq!(argv, vec!["push", "team", "feat"]);
        git_in(
            repo.path(),
            &["config", "branch.feat.merge", "refs/heads/feat"],
        );
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("feat"), false).unwrap();
        assert_eq!(argv, vec!["push", "team", "feat"]);
    }

    /// The branches a bare repository has.
    fn branches_of(bare: &tempfile::TempDir) -> String {
        git_text(
            bare.path(),
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )
        .unwrap()
        .trim()
        .to_string()
    }

    /// The URL of a bare repository as a destination shows it.
    fn shown_url(bare: &tempfile::TempDir) -> String {
        crate::ledger::redact::url_for_display(bare.path().to_str().unwrap()).display
    }

    /// Asks where `branch` goes, and pushes it there.
    fn publish(repo: &tempfile::TempDir, branch: &str) -> PushDestination {
        let path = repo_path(repo);
        let to = GitWriter::push_destination(&path, branch).expect("a destination");
        let argv = GitWriter::plan_confirmed_push(&path, branch, &to).expect("a plan");
        GitWriter::push_planned(&path, &argv).expect("a push");
        to
    }

    #[test]
    fn a_confirmed_push_ignores_what_the_checked_out_branch_tracks() {
        let (repo, origin, team) = two_remote_repo();
        git_in(repo.path(), &["push", "-q", "-u", "team", "main"]);
        git_in(repo.path(), &["branch", "--no-track", "feat"]);

        let to = publish(&repo, "feat");
        assert_eq!(to.remote, "origin");
        assert_eq!(to.url, shown_url(&origin));
        assert_eq!(branches_of(&origin), "feat");
        assert_eq!(branches_of(&team), "main", "feat is not published here");
        // The branch tracks what it was pushed to.
        assert_eq!(
            config_get_exact(repo.path(), "branch.feat.remote").unwrap(),
            Some("origin".to_string())
        );
    }

    /// `origin` is where an unpublished branch goes, and the checked-out branch
    /// uses another remote. Whichever of the two is the person's fork, nothing
    /// is pushed until they have said which.
    #[test]
    fn a_push_nobody_confirmed_is_refused_where_two_remotes_could_be_meant() {
        for other in ["upstream", "fork"] {
            let (origin, second) = (init_bare(), init_bare());
            let repo = init_repo_with_commit();
            let path = repo_path(&repo);
            for (name, bare) in [("origin", &origin), (other, &second)] {
                let url = bare.path().to_str().unwrap();
                git_in(repo.path(), &["remote", "add", name, url]);
            }
            git_in(repo.path(), &["push", "-q", "-u", other, "main"]);
            git_in(repo.path(), &["branch", "--no-track", "feat"]);

            let refused = GitWriter::push(&path, None, Some("feat"), false)
                .unwrap_err()
                .into_message();
            for named in [
                "go to origin,".to_string(),
                format!("`main` pushes to {other}."),
                format!("git config branch.feat.pushRemote {other}"),
            ] {
                assert!(refused.contains(&named), "{refused}");
            }
            assert_eq!(branches_of(&origin), "");
            assert_eq!(branches_of(&second), "main");
            // What a stack asks before its first push answers the same.
            let asked = GitWriter::unconfirmed_push_destination(&path, "feat").unwrap_err();
            assert_eq!(asked.into_message(), refused);

            // The way on that the text gives.
            let own = "branch.feat.pushRemote";
            git_in(repo.path(), &["config", own, other]);
            let to = GitWriter::unconfirmed_push_destination(&path, "feat").unwrap();
            assert_eq!(to.remote, other);
            git_in(repo.path(), &["config", "--unset", own]);

            // A person who is shown the destination can agree to it.
            assert_eq!(publish(&repo, "feat").remote, "origin");
            assert_eq!(branches_of(&origin), "feat");
        }
    }

    /// `git switch -c feat company/main` makes the company's repository the
    /// remote of `feat`. That says where it started, not where to publish it.
    #[test]
    fn a_branch_only_started_from_a_remote_is_not_pushed_there_unasked() {
        for own in ["origin", "mine"] {
            let (fork, company) = (init_bare(), init_bare());
            let repo = init_repo_with_commit();
            let path = repo_path(&repo);
            for (name, bare) in [(own, &fork), ("company", &company)] {
                let url = bare.path().to_str().unwrap();
                git_in(repo.path(), &["remote", "add", name, url]);
            }
            git_in(repo.path(), &["push", "-q", "company", "main"]);
            git_in(
                repo.path(),
                &["checkout", "-q", "-b", "feat", "--track", "company/main"],
            );

            let refused = GitWriter::push(&path, None, Some("feat"), false)
                .unwrap_err()
                .into_message();
            for named in [
                "only started from company/main",
                "git config branch.feat.pushRemote company",
            ] {
                assert!(refused.contains(named), "{refused}");
            }
            if own == "origin" {
                assert!(refused.contains("pushRemote origin"), "{refused}");
            }
            let asked = GitWriter::unconfirmed_push_destination(&path, "feat").unwrap_err();
            assert_eq!(asked.into_message(), refused);
            assert_eq!(branches_of(&company), "main");

            // Agreed to once, and pushed there: that is its place from then on.
            assert_eq!(publish(&repo, "feat").remote, "company");
            let to = GitWriter::unconfirmed_push_destination(&path, "feat").unwrap();
            assert_eq!(to.remote, "company");
        }
    }

    /// The remote it started from is also the usual one, and the checked-out
    /// branch pushes to another, as for a branch that tracks nothing.
    #[test]
    fn a_branch_only_started_from_the_usual_remote_is_asked_about_too() {
        let (repo, origin, team) = two_remote_repo();
        let path = repo_path(&repo);
        git_in(repo.path(), &["push", "-q", "origin", "main"]);
        git_in(repo.path(), &["branch", "--track", "feat", "origin/main"]);
        // `main` tracks nothing yet: one place is meant.
        assert!(GitWriter::plan_push(&path, None, Some("feat"), false).is_ok());

        git_in(repo.path(), &["push", "-q", "-u", "team", "main"]);
        let refused = GitWriter::push(&path, None, Some("feat"), false)
            .unwrap_err()
            .into_message();
        for named in ["only started from origin/main", "`main` pushes to team."] {
            assert!(refused.contains(named), "{refused}");
        }
        assert_eq!(branches_of(&origin), "main");

        // A setting of its own is an answer.
        git_in(repo.path(), &["config", "branch.feat.pushRemote", "team"]);
        GitWriter::push(&path, None, Some("feat"), false).expect("a push");
        assert_eq!(branches_of(&team), "feat\nmain");
    }

    /// Git allows `;`, `$`, `(` and `'` in a branch's name, and a person pastes the
    /// command into a shell.
    #[test]
    fn the_commands_a_refusal_gives_are_quoted_for_a_shell() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["push", "-q", "-u", "team", "main"]);
        git_in(repo.path(), &["branch", "--no-track", "x;y$(z)"]);
        let refused = GitWriter::plan_push(&repo_path(&repo), None, Some("x;y$(z)"), false)
            .unwrap_err()
            .into_message();
        for remote in ["origin", "team"] {
            let command = format!("`git config 'branch.x;y$(z).pushRemote' {remote}`");
            assert!(refused.contains(&command), "{refused}");
        }
    }

    /// The setting the refusal above recommends, and the one for the whole
    /// checkout, decide where the first push of the checked-out branch goes.
    #[test]
    fn the_first_push_of_the_checked_out_branch_goes_to_the_remote_chosen_for_it() {
        for setting in ["branch.feat.pushRemote", "remote.pushDefault"] {
            let (origin, fork) = (init_bare(), init_bare());
            let repo = init_repo_with_commit();
            let path = repo_path(&repo);
            for (name, bare) in [("origin", &origin), ("fork", &fork)] {
                let url = bare.path().to_str().unwrap();
                git_in(repo.path(), &["remote", "add", name, url]);
            }
            git_in(repo.path(), &["checkout", "-q", "-b", "feat"]);
            let planned = |remote: &str| {
                let to = GitWriter::push_destination(&path, "feat").unwrap();
                assert_eq!(to.remote, remote, "{setting}: what a person is shown");
                let to = GitWriter::unconfirmed_push_destination(&path, "feat").unwrap();
                assert_eq!(to.remote, remote, "{setting}: what a stack asks");
                let [plain, forced] = plan_plain_and_forced(&repo);
                assert_eq!(plain.unwrap(), ["push", "-u", remote, "feat"], "{setting}");
                let mut expected = vec!["push"];
                expected.extend(FORCE_PAIR);
                expected.extend(["-u", remote, "feat"]);
                assert_eq!(forced.unwrap(), expected, "{setting}");
            };

            // Without a setting it stays the choice for an unpublished branch.
            planned("origin");
            // A name that is no remote is refused, not replaced by `origin`.
            git_in(repo.path(), &["config", setting, "gone"]);
            for refused in plan_plain_and_forced(&repo) {
                let refused = refused.unwrap_err().into_message();
                assert!(refused.contains(setting), "{refused}");
            }

            git_in(repo.path(), &["config", setting, "fork"]);
            planned("fork");
            GitWriter::push(&path, None, None, false).expect("a push");
            assert_eq!(branches_of(&fork), "feat", "{setting}");
            assert_eq!(branches_of(&origin), "", "{setting}");
            assert_eq!(
                config_get_exact(repo.path(), "branch.feat.remote").unwrap(),
                Some("fork".to_string()),
                "{setting}: the branch tracks what it was pushed to"
            );
        }
    }

    #[test]
    fn a_push_nobody_confirmed_goes_where_the_checked_out_branch_pushes_too() {
        let (repo, origin, team) = two_remote_repo();
        let path = repo_path(&repo);
        git_in(repo.path(), &["push", "-q", "-u", "origin", "main"]);
        git_in(repo.path(), &["branch", "--no-track", "feat"]);
        GitWriter::push(&path, None, Some("feat"), false).expect("one place is meant");
        assert_eq!(branches_of(&origin), "feat\nmain");

        // It is where the checked-out branch pushes that counts, not what it tracks.
        git_in(repo.path(), &["config", "branch.main.remote", "team"]);
        git_in(repo.path(), &["config", "branch.main.pushRemote", "origin"]);
        assert!(GitWriter::plan_push(&path, None, Some("feat"), false).is_ok());
        // Someone's fork, by its URL, is not a remote that could be meant.
        git_in(
            repo.path(),
            &["config", "branch.main.pushRemote", "https://example.test/a"],
        );
        assert!(GitWriter::plan_push(&path, None, Some("feat"), false).is_ok());
        assert_eq!(branches_of(&team), "");
    }

    #[test]
    fn a_confirmed_push_names_the_only_remote() {
        let company = init_bare();
        let repo = init_repo_with_commit();
        let url = company.path().to_str().unwrap();
        git_in(repo.path(), &["remote", "add", "company", url]);
        let to = publish(&repo, "main");
        assert_eq!(to.remote, "company");
        assert_eq!(to.url, shown_url(&company));
        assert_eq!(branches_of(&company), "main");
    }

    #[test]
    fn a_confirmed_push_follows_the_branchs_own_configuration_as_git_does() {
        let (repo, origin, team) = two_remote_repo();
        git_in(repo.path(), &["branch", "--no-track", "feat"]);
        // What git itself answers, wherever it has an answer.
        let gits = || {
            git_text(
                repo.path(),
                &[
                    "for-each-ref",
                    "--format=%(push:remotename)",
                    "refs/heads/feat",
                ],
            )
            .unwrap()
            .trim()
            .to_string()
        };
        let ours = || {
            GitWriter::push_destination(&repo_path(&repo), "feat")
                .unwrap()
                .remote
        };
        git_in(repo.path(), &["config", "branch.feat.remote", "team"]);
        assert_eq!((ours(), gits()), ("team".into(), "team".into()));
        git_in(repo.path(), &["config", "remote.pushDefault", "origin"]);
        assert_eq!((ours(), gits()), ("origin".into(), "origin".into()));
        git_in(repo.path(), &["config", "branch.feat.pushRemote", "team"]);
        assert_eq!((ours(), gits()), ("team".into(), "team".into()));

        publish(&repo, "feat");
        assert_eq!(branches_of(&team), "feat");
        assert_eq!(branches_of(&origin), "");
    }

    #[test]
    fn a_confirmed_push_prefers_checkout_default_remote() {
        let (repo, origin, team) = two_remote_repo();
        git_in(repo.path(), &["config", "checkout.defaultRemote", "team"]);
        git_in(repo.path(), &["branch", "--no-track", "feat"]);
        assert_eq!(publish(&repo, "feat").remote, "team");
        assert_eq!(branches_of(&team), "feat");
        assert_eq!(branches_of(&origin), "");
    }

    #[test]
    fn a_push_whose_destination_changed_since_it_was_confirmed_is_refused() {
        let (repo, origin, team) = two_remote_repo();
        let path = repo_path(&repo);
        let confirmed = GitWriter::push_destination(&path, "main").unwrap();
        let refused = || {
            GitWriter::plan_confirmed_push(&path, "main", &confirmed)
                .unwrap_err()
                .into_message()
        };

        // Another remote by now.
        git_in(repo.path(), &["config", "checkout.defaultRemote", "team"]);
        let message = refused();
        assert!(message.contains("now goes to team"), "{message}");
        git_in(
            repo.path(),
            &["config", "--unset", "checkout.defaultRemote"],
        );
        assert!(GitWriter::plan_confirmed_push(&path, "main", &confirmed).is_ok());

        // The same name, pushing to another repository.
        let elsewhere = team.path().to_str().unwrap();
        git_in(
            repo.path(),
            &["remote", "set-url", "--push", "origin", elsewhere],
        );
        let message = refused();
        assert!(message.contains(&shown_url(&team)), "{message}");
        assert_eq!(branches_of(&origin), "");
        assert_eq!(branches_of(&team), "");
    }

    #[test]
    fn a_push_without_one_clear_destination_is_refused() {
        let repo = init_repo_with_commit();
        let path = repo_path(&repo);
        let refused = || {
            GitWriter::push_destination(&path, "main")
                .unwrap_err()
                .into_message()
        };
        assert!(refused().contains("no remotes"), "{}", refused());
        for name in ["alpha", "beta"] {
            git_in(
                repo.path(),
                &["remote", "add", name, "https://example.test/app.git"],
            );
        }
        assert!(refused().contains("cannot choose among"), "{}", refused());
        git_in(repo.path(), &["config", "branch.main.remote", "gone"]);
        assert!(refused().contains("not a remote of this"), "{}", refused());
        git_in(repo.path(), &["config", "branch.main.remote", "alpha"]);
        git_in(
            repo.path(),
            &[
                "config",
                "remote.alpha.push",
                "refs/heads/*:refs/heads/me/*",
            ],
        );
        assert!(refused().contains("somewhere else"), "{}", refused());
    }

    /// `git push origin feat` writes `main` when git's configuration maps the
    /// branch to it. No push that names the branch goes there, whichever way it
    /// is planned.
    #[test]
    fn a_push_that_would_land_on_another_branch_is_refused() {
        let start = || {
            let origin = init_bare();
            let repo = init_repo_with_commit();
            let url = origin.path().to_str().unwrap();
            git_in(repo.path(), &["remote", "add", "origin", url]);
            git_in(repo.path(), &["push", "-q", "-u", "origin", "main"]);
            git_in(repo.path(), &["checkout", "-q", "-b", "feat"]);
            git_in(repo.path(), &["config", "branch.feat.remote", "origin"]);
            git_in(
                repo.path(),
                &["config", "branch.feat.merge", "refs/heads/main"],
            );
            git_in(
                repo.path(),
                &["commit", "-q", "--allow-empty", "-m", "unreviewed"],
            );
            (repo, origin)
        };
        for (key, value, why) in [
            (
                "push.default",
                "upstream",
                "to refs/heads/main (push.default)",
            ),
            (
                "remote.origin.push",
                "refs/heads/feat:refs/heads/main",
                "to refs/heads/main (remote.origin.push)",
            ),
            (
                "remote.origin.push",
                "refs/heads/f*t:refs/heads/x*y",
                "to refs/heads/xeay (remote.origin.push)",
            ),
            // Sent by the same name, and forced without a lease.
            (
                "remote.origin.push",
                "+refs/heads/*:refs/heads/*",
                "forces it",
            ),
        ] {
            let (repo, origin) = start();
            let path = repo_path(&repo);
            git_in(repo.path(), &["config", key, value]);
            for refused in [
                GitWriter::unconfirmed_push_destination(&path, "feat").map(drop),
                GitWriter::push_destination(&path, "feat").map(drop),
                GitWriter::named_push_destination(&path, "origin", "feat").map(drop),
                GitWriter::plan_push(&path, None, Some("feat"), false).map(drop),
                GitWriter::plan_push(&path, Some("origin"), Some("feat"), false).map(drop),
                GitWriter::plan_push(&path, Some("origin"), Some("feat"), true).map(drop),
                GitWriter::push(&path, None, Some("feat"), false).map(drop),
            ] {
                let refused = refused.unwrap_err().into_message();
                assert!(refused.contains(why), "{value}: {refused}");
            }
            assert_eq!(branches_of(&origin), "main");
            assert_eq!(
                git_text(origin.path(), &["rev-parse", "main"]).unwrap(),
                git_text(repo.path(), &["rev-parse", "main"]).unwrap(),
                "{value}: main did not move"
            );
        }

        // The first push of the checked-out branch names it too.
        let (repo, origin) = start();
        let path = repo_path(&repo);
        git_in(repo.path(), &["branch", "--unset-upstream"]);
        git_in(
            repo.path(),
            &[
                "config",
                "remote.origin.push",
                "refs/heads/*:refs/heads/main",
            ],
        );
        let refused = GitWriter::push(&path, None, None, false).unwrap_err();
        let refused = refused.into_message();
        assert!(refused.contains("to refs/heads/main"), "{refused}");
        assert_eq!(branches_of(&origin), "main");

        // One that keeps the name, or that git does not apply to this branch, sends
        // it to no other place.
        let (repo, origin) = start();
        let path = repo_path(&repo);
        for refspec in [
            "HEAD",
            "HEAD:refs/for/main",
            "refs/heads/release:refs/heads/prod",
            "+refs/heads/wip/*:refs/heads/wip/*",
            "refs/heads/*:refs/heads/*",
            "refs/heads/feat:refs/heads/main",
        ] {
            git_in(
                repo.path(),
                &["config", "--add", "remote.origin.push", refspec],
            );
        }
        let to = GitWriter::named_push_destination(&path, "origin", "feat").unwrap();
        assert_eq!(to.remote, "origin");
        GitWriter::push(&path, None, Some("feat"), false).expect("a push");
        assert_eq!(branches_of(&origin), "feat\nmain");

        // Nor does an exclusion of another branch.
        let (repo, origin) = start();
        let path = repo_path(&repo);
        for [key, value] in [
            ["push.default", "upstream"],
            ["remote.origin.push", "refs/heads/*:refs/heads/*"],
            ["remote.origin.push", "^refs/heads/wip/*"],
        ] {
            git_in(repo.path(), &["config", "--add", key, value]);
        }
        GitWriter::push(&path, Some("origin"), Some("feat"), false).expect("a push");
        assert_eq!(branches_of(&origin), "feat\nmain");

        // One that renames or forces does not apply to a branch that is excluded.
        for of_it in [
            "refs/heads/feat:refs/heads/main",
            "+refs/heads/*:refs/heads/*",
        ] {
            let (repo, origin) = start();
            let path = repo_path(&repo);
            for value in [of_it, "^refs/heads/feat"] {
                git_in(
                    repo.path(),
                    &["config", "--add", "remote.origin.push", value],
                );
            }
            GitWriter::push(&path, Some("origin"), Some("feat"), false).expect("a push");
            assert_eq!(branches_of(&origin), "feat\nmain");
        }

        // A short name on the right side can be another ref of the remote's, and a branch
        // that is excluded goes where `push.default` says.
        for (settings, why) in [
            (
                &[["remote.origin.push", "refs/heads/feat:main"]][..],
                "to main (remote.origin.push)",
            ),
            (
                &[["remote.origin.push", "refs/heads/*:*"]],
                "to the short name feat",
            ),
            (
                // Git can still apply one with a `*` that renames to an excluded branch.
                &[
                    ["remote.origin.push", "refs/heads/*:refs/heads/x/*"],
                    ["remote.origin.push", "^refs/heads/feat"],
                ],
                "to refs/heads/x/feat (remote.origin.push)",
            ),
            (
                &[
                    ["push.default", "upstream"],
                    ["remote.origin.push", "refs/heads/*:refs/heads/*"],
                    ["remote.origin.push", "^refs/heads/fe*"],
                ],
                "to refs/heads/main (push.default)",
            ),
        ] {
            let (repo, origin) = start();
            let path = repo_path(&repo);
            for [key, value] in settings {
                git_in(repo.path(), &["config", "--add", key, value]);
            }
            let refused = GitWriter::push(&path, Some("origin"), Some("feat"), false).unwrap_err();
            let refused = refused.into_message();
            assert!(refused.contains(why), "{refused}");
            assert_eq!(branches_of(&origin), "main");
        }
    }

    #[test]
    fn a_branch_named_alone_from_a_detached_head_still_plans() {
        let (repo, _origin, _team) = two_remote_repo();
        git_in(repo.path(), &["checkout", "-q", "--detach"]);
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("main"), false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "origin", "main"]);
    }

    #[test]
    fn explicit_branch_push_sets_upstream_only_when_unconfigured() {
        let (repo, _origin, _team) = two_remote_repo();
        // Configure upstream on HEAD (`main`) so the test proves upstream lookup
        // inspects the explicit target branch rather than HEAD.
        git_in(repo.path(), &["config", "branch.main.remote", "origin"]);
        git_in(
            repo.path(),
            &["config", "branch.main.merge", "refs/heads/main"],
        );
        git_in(repo.path(), &["branch", "feat/stack-a"]);

        // Unconfigured explicit branch gets `-u`.
        let argv =
            GitWriter::plan_push(&repo_path(&repo), None, Some("feat/stack-a"), false).unwrap();
        assert_eq!(argv, vec!["push", "-u", "origin", "feat/stack-a"]);

        // Executing the push actually records upstream tracking for the non-HEAD branch.
        GitWriter::push(&repo_path(&repo), None, Some("feat/stack-a"), false)
            .expect("initial explicit branch push succeeds and sets upstream");
        assert_eq!(
            branch_upstream(repo.path(), "feat/stack-a").unwrap(),
            BranchUpstream::Configured
        );

        // Once upstream is configured, subsequent pushes omit `-u`.
        let argv =
            GitWriter::plan_push(&repo_path(&repo), None, Some("feat/stack-a"), false).unwrap();
        assert_eq!(argv, vec!["push", "origin", "feat/stack-a"]);

        // A non-HEAD branch tracking a different remote preserves its upstream without `-u`.
        git_in(
            repo.path(),
            &["config", "branch.feat/stack-a.remote", "team"],
        );
        let argv =
            GitWriter::plan_push(&repo_path(&repo), None, Some("feat/stack-a"), false).unwrap();
        assert_eq!(argv, vec!["push", "team", "feat/stack-a"]);

        // Symbolic HEAD is not a local branch name and must not pass `-u`.
        let argv = GitWriter::plan_push(&repo_path(&repo), None, Some("HEAD"), false).unwrap();
        assert_eq!(argv, vec!["push", "origin", "HEAD"]);

        // Refspecs containing `:` remain rejected.
        assert!(
            GitWriter::plan_push(&repo_path(&repo), None, Some("feat/stack-a:other"), false)
                .is_err()
        );
    }

    #[test]
    fn push_planned_refuses_a_raw_force_flag() {
        let repo = init_repo_with_commit();
        let err = GitWriter::push_planned(
            &repo_path(&repo),
            &["push".into(), "--force".into(), "origin".into()],
        )
        .unwrap_err();
        assert_eq!(
            err, "Invalid ref name",
            "raw --force starts with '-' so validate_ref_name must refuse it before git runs"
        );
    }

    #[test]
    fn a_force_push_plans_the_lease_and_includes_pair() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let forced =
            GitWriter::plan_push(&repo_path(&repo), Some("origin"), Some("main"), true).unwrap();
        assert_eq!(
            forced,
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "origin",
                "main"
            ]
        );
        let plain =
            GitWriter::plan_push(&repo_path(&repo), Some("origin"), Some("main"), false).unwrap();
        assert_eq!(plain, vec!["push", "origin", "main"]);
        let nested =
            GitWriter::plan_push(&repo_path(&repo), Some("origin"), Some("feat/x"), true).unwrap();
        assert_eq!(&nested[1..3], FORCE_PUSH_FLAGS);
    }

    #[test]
    fn push_options_serde_defaults_and_rejects_unknown_fields() {
        let default: PushOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(default, PushOptions::default());
        assert!(!default.follow_tags);
        assert!(!default.atomic);

        let full: PushOptions =
            serde_json::from_str(r#"{"follow_tags":true,"atomic":true}"#).unwrap();
        assert_eq!(
            full,
            PushOptions {
                follow_tags: true,
                atomic: true,
            }
        );

        assert!(serde_json::from_str::<PushOptions>(r#"{"unknown_flag":true}"#).is_err());
    }

    #[test]
    fn plan_push_emits_follow_tags_and_atomic_in_expected_order() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let both = PushOptions {
            follow_tags: true,
            atomic: true,
        };
        let unpublished =
            GitWriter::plan_push_with_options(&repo_path(&repo), None, None, false, both).unwrap();
        assert_eq!(
            unpublished,
            vec!["push", "--follow-tags", "--atomic", "-u", "origin", "main"]
        );

        let unpublished_forced =
            GitWriter::plan_push_with_options(&repo_path(&repo), None, None, true, both).unwrap();
        assert_eq!(
            unpublished_forced,
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "--follow-tags",
                "--atomic",
                "-u",
                "origin",
                "main"
            ]
        );

        let explicit_forced = GitWriter::plan_push_with_options(
            &repo_path(&repo),
            Some("origin"),
            Some("feat/release"),
            true,
            both,
        )
        .unwrap();
        assert_eq!(
            explicit_forced,
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "--follow-tags",
                "--atomic",
                "origin",
                "feat/release"
            ]
        );
        let vouched = force_push_command(repo.path(), &explicit_forced)
            .expect("unprotected branch force push with safe flags keeps HostCommand parity");
        assert_eq!(
            &*vouched.line(),
            &[
                "git",
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "--follow-tags",
                "--atomic",
                "origin",
                "feat/release"
            ]
        );
        let protected_forced = GitWriter::plan_push_with_options(
            &repo_path(&repo),
            Some("origin"),
            Some("main"),
            true,
            both,
        )
        .unwrap();
        assert!(
            force_push_command(repo.path(), &protected_forced).is_none(),
            "protected branch must still fall through to guard's force_push hard rule"
        );
    }

    #[test]
    fn push_follow_tags_and_atomic_delivers_reachable_annotated_tags_to_bare_remote() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(repo.path(), &["tag", "-a", "v1.0.0", "-m", "Release 1.0.0"]);
        git_in(repo.path(), &["tag", "lightweight-tag"]);

        let args = GitWriter::plan_push_with_options(
            &repo_path(&repo),
            None,
            None,
            false,
            PushOptions {
                follow_tags: true,
                atomic: true,
            },
        )
        .unwrap();
        GitWriter::push_planned(&repo_path(&repo), &args)
            .expect("push with --follow-tags --atomic should succeed against bare remote");

        let remote_tags = git_text(origin.path(), &["tag", "--list"]).unwrap();
        let tags: Vec<&str> = remote_tags.lines().collect();
        assert!(tags.contains(&"v1.0.0"), "annotated tag missing: {tags:?}");
        assert!(
            !tags.contains(&"lightweight-tag"),
            "lightweight tag must not be pushed by --follow-tags: {tags:?}"
        );
    }

    #[test]
    fn push_planned_accepts_only_the_exact_force_pair() {
        let origin = init_bare();
        let repo = init_repo_with_commit();
        git_in(
            repo.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let run = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            GitWriter::push_planned(&repo_path(&repo), &args)
        };
        run(&[
            "push",
            "--force-with-lease",
            "--force-if-includes",
            "-u",
            "origin",
            "main",
        ])
        .expect("the pair, with -u, pushes");
        run(&[
            "push",
            "--force-with-lease",
            "--force-if-includes",
            "origin",
            "main",
        ])
        .expect("the pair pushes");
        for refused in [
            vec!["push", "--force", "origin", "main"],
            vec!["push", "-f", "origin", "main"],
            vec![
                "push",
                "--force-with-lease=main:abc",
                "--force-if-includes",
                "origin",
            ],
            vec!["push", "--force-with-lease", "origin", "main"],
            vec!["push", "--force-if-includes", "origin", "main"],
            vec![
                "push",
                "--force-with-lease",
                "--force-with-lease",
                "--force-if-includes",
                "origin",
            ],
            vec![
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "--no-verify",
                "origin",
            ],
        ] {
            assert!(run(&refused).is_err(), "{refused:?} must be refused");
        }
    }

    #[test]
    fn force_push_is_refused_without_force_if_includes_and_names_it() {
        use crate::engine::git_cli::{GitPreflight, GitPreflightStatus};
        let probe = |status, line: &str| GitPreflight {
            status,
            version: Some(line.to_string()),
            message: Some("too old".into()),
        };
        let err =
            require_force_if_includes(&probe(GitPreflightStatus::Outdated, "git version 2.29.3"))
                .unwrap_err();
        assert!(
            err.contains("--force-if-includes") && err.contains("2.30") && err.contains("older"),
            "{err}",
            err = err.message()
        );
        let below_floor =
            require_force_if_includes(&probe(GitPreflightStatus::Outdated, "git version 2.34.1"))
                .unwrap_err();
        assert!(
            below_floor.contains("2.34.1")
                && below_floor.contains("minimum")
                && !below_floor.contains("2.30")
                && !below_floor.contains("older"),
            "2.34.1 has the flag and must not be told it lacks it: {below_floor}",
            below_floor = below_floor.message()
        );
        let ancient =
            require_force_if_includes(&probe(GitPreflightStatus::Outdated, "git version 2.29.0"))
                .unwrap_err();
        assert!(
            ancient.contains("--force-if-includes"),
            "{ancient}",
            ancient = ancient.message()
        );
        assert!(
            require_force_if_includes(&probe(GitPreflightStatus::Ok, "git version 2.36.0")).is_ok()
        );
    }

    /// A background fetch moves `origin/main` to a commit the user never
    /// integrated; amending and force pushing then satisfies a bare
    /// `--force-with-lease` and destroys it. With `--force-if-includes` the
    /// push is refused and the remote keeps the other clone's commit. (On the
    /// pre-fix argv, `git push --force-with-lease origin main` here succeeds
    /// and the remote ref becomes the amended commit.)
    #[test]
    fn force_push_after_auto_fetch_cannot_destroy_an_unseen_commit() {
        let (local, origin) = diverged_clone();
        let remote_tip = |dir: &Path| git_text(dir, &["rev-parse", "refs/heads/main"]).unwrap();
        let theirs = remote_tip(origin.path());
        GitWriter::auto_fetch(&repo_path(&local)).expect("auto-fetch runs");
        git_ok(
            local.path(),
            &["commit", "-q", "--amend", "-m", "mine, amended"],
        );
        let err = GitWriter::push(&repo_path(&local), Some("origin"), Some("main"), true)
            .expect_err("the lease must hold against an unseen commit");
        assert!(!err.message().is_empty());
        assert_eq!(
            remote_tip(origin.path()),
            theirs,
            "the remote ref is untouched"
        );

        // The control: the argv this replaces overwrites it.
        git_ok(
            local.path(),
            &["push", "-q", "--force-with-lease", "origin", "main"],
        );
        assert_ne!(
            remote_tip(origin.path()),
            theirs,
            "a bare lease is what auto-fetch defeats"
        );
    }

    #[test]
    fn repo_mutation_lock_prunes_idle_locks_at_cap() {
        let held_lock = repo_mutation_lock(Path::new("/mock/repo_held"));
        for i in 0..70 {
            let path = format!("/mock/repo_{i}");
            let _ = repo_mutation_lock(Path::new(&path));
        }
        let reacquired = repo_mutation_lock(Path::new("/mock/repo_held"));
        assert!(Arc::ptr_eq(&held_lock, &reacquired));
    }

    /// Installs an executable `name` hook in `dir`'s default hooks directory.
    fn install_hook(dir: &std::path::Path, name: &str, body: &str) {
        let path = dir.join(".git/hooks").join(name);
        crate::test_support::write_git_script(&path, &format!("#!/bin/sh\n{body}\n"), true);
    }

    fn head_oid(dir: &tempfile::TempDir) -> String {
        git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    /// A hook that outlives the hook budget is stopped, and the error names
    /// the hook rather than calling it a git hang.
    #[test]
    fn a_hook_past_its_budget_is_named_in_the_timeout() {
        let dir = init_repo_with_commit();
        install_hook(dir.path(), "pre-commit", "sleep 30");
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let before = head_oid(&dir);
        let started = std::time::Instant::now();
        let err = crate::engine::git_cli::hooks::with_hook_timeout(
            std::time::Duration::from_secs(2),
            || GitWriter::commit(&repo_path(&dir), "never lands", false),
        )
        .unwrap_err();
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(20)),
            "{err}",
            err = err.message()
        );
        assert!(
            err.contains("git commit timed out after "),
            "{err}",
            err = err.message()
        );
        assert!(
            err.contains("pre-commit"),
            "the hook must be named: {err}",
            err = err.message()
        );
        assert!(
            !err.contains("commit-msg"),
            "only installed hooks are named: {err}",
            err = err.message()
        );
        assert_eq!(head_oid(&dir), before);
    }

    /// `--no-verify` bypasses a failing pre-commit hook for both staged commits
    /// and quick commits, while `SecretPolicy::Enforce` still blocks staged
    /// secrets regardless of `no_verify`.
    #[test]
    fn no_verify_bypasses_failing_pre_commit_hook_but_still_enforces_secret_scan() {
        let dir = init_repo_with_commit();
        install_hook(dir.path(), "pre-commit", "echo 'hook refused' >&2\nexit 1");

        // 1. Staged commit fails when no_verify is false, succeeds when true.
        std::fs::write(dir.path().join("tracked.txt"), "staged change\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let before = head_oid(&dir);
        let err = GitWriter::commit_with_policy(
            &repo_path(&dir),
            "feat: blocked by hook",
            false,
            SecretPolicy::Enforce,
            false,
        )
        .unwrap_err();
        assert!(
            err.message().contains("hook refused"),
            "expected pre-commit hook failure, got: {}",
            err.message()
        );
        assert_eq!(head_oid(&dir), before);

        GitWriter::commit_with_policy(
            &repo_path(&dir),
            "feat: bypass hook",
            false,
            SecretPolicy::Enforce,
            true,
        )
        .expect("commit_with_policy with no_verify=true should bypass pre-commit hook");
        let after_staged = head_oid(&dir);
        assert_ne!(after_staged, before);

        // 2. Quick commit fails when no_verify is false, succeeds when true.
        std::fs::write(dir.path().join("tracked.txt"), "quick change\n").unwrap();
        let err = GitWriter::quick_commit_with_policy(
            &repo_path(&dir),
            "feat: quick blocked by hook",
            SecretPolicy::Enforce,
            false,
        )
        .unwrap_err();
        assert!(
            err.message().contains("hook refused"),
            "expected pre-commit hook failure on quick commit, got: {}",
            err.message()
        );
        assert_eq!(head_oid(&dir), after_staged);

        GitWriter::quick_commit_with_policy(
            &repo_path(&dir),
            "feat: quick bypass hook",
            SecretPolicy::Enforce,
            true,
        )
        .expect("quick_commit_with_policy with no_verify=true should bypass pre-commit hook");
        let after_quick = head_oid(&dir);
        assert_ne!(after_quick, after_staged);

        // 3. SecretPolicy::Enforce still blocks staged secrets even when no_verify is true.
        let synthetic_token = format!("{}_{}", "ghp", "0123456789abcdef0123456789abcdef0123");
        std::fs::write(
            dir.path().join("secret.env"),
            format!("TOKEN={synthetic_token}\n"),
        )
        .unwrap();
        git_in(dir.path(), &["add", "secret.env"]);
        let secret_err = GitWriter::commit_with_policy(
            &repo_path(&dir),
            "feat: should still block secret",
            false,
            SecretPolicy::Enforce,
            true,
        )
        .unwrap_err();
        assert_eq!(
            secret_err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert_eq!(head_oid(&dir), after_quick);

        let quick_secret_err = GitWriter::quick_commit_with_policy(
            &repo_path(&dir),
            "feat: quick should still block secret",
            SecretPolicy::Enforce,
            true,
        )
        .unwrap_err();
        assert_eq!(
            quick_secret_err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert_eq!(head_oid(&dir), after_quick);
    }

    /// The user can stop a slow hook from the UI; the commit does not land
    /// and the hook's process goes with git's.
    #[test]
    fn a_running_hook_is_cancelled_on_request() {
        let dir = init_repo_with_commit();
        let marker = dir.path().join(".git/hook-started");
        install_hook(
            dir.path(),
            "pre-commit",
            &format!("touch {}\nsleep 30", crate::test_support::sh_quote(&marker)),
        );
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let before = head_oid(&dir);
        let canonical = dir.path().canonicalize().unwrap();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !marker.exists() {
                assert!(std::time::Instant::now() < deadline, "hook never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            crate::engine::git_cli::cancel_hooked_git(&canonical)
        });
        let started = std::time::Instant::now();
        let err = GitWriter::commit(&repo_path(&dir), "never lands", false).unwrap_err();
        assert_eq!(canceller.join().unwrap(), 1, "one run was in flight");
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(20)),
            "{err}",
            err = err.message()
        );
        assert!(
            crate::engine::git_cli::is_hooked_git_cancelled(err.message()),
            "{err}",
            err = err.message()
        );
        assert!(err.contains("pre-commit"), "{err}", err = err.message());
        assert_eq!(head_oid(&dir), before);
    }

    /// A cancel or a deadline asks git to stop before it insists: git removes
    /// its own `.git/index.lock` on SIGTERM, and loses the ability to on
    /// SIGKILL. The next commit must not trip over the dead one's lock.
    #[cfg(unix)]
    fn assert_no_stale_index_lock_and_next_commit_lands(dir: &tempfile::TempDir) {
        let lock = dir.path().join(".git/index.lock");
        assert!(!lock.exists(), "the stopped commit left {}", lock.display());
        std::fs::remove_file(dir.path().join(".git/hooks/pre-commit")).unwrap();
        let before = head_oid(dir);
        GitWriter::commit_files(&repo_path(dir), "after the stop", &["tracked.txt".into()])
            .expect("the next commit succeeds first try");
        assert_ne!(head_oid(dir), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_commit_leaves_no_index_lock() {
        let dir = init_repo_with_commit();
        let marker = dir.path().join(".git/hook-started");
        install_hook(
            dir.path(),
            "pre-commit",
            &format!("touch '{}'\nsleep 30", marker.display()),
        );
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let canonical = dir.path().canonicalize().unwrap();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !marker.exists() {
                assert!(std::time::Instant::now() < deadline, "hook never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            crate::engine::git_cli::cancel_hooked_git(&canonical)
        });
        // `--only` keeps `.git/index.lock` held while the hook runs.
        let err = GitWriter::commit_files(&repo_path(&dir), "never lands", &["tracked.txt".into()])
            .unwrap_err();
        assert_eq!(canceller.join().unwrap(), 1, "one run was in flight");
        assert!(
            crate::engine::git_cli::is_hooked_git_cancelled(err.message()),
            "{err}",
            err = err.message()
        );
        assert_no_stale_index_lock_and_next_commit_lands(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_commit_stopped_at_its_deadline_leaves_no_index_lock() {
        let dir = init_repo_with_commit();
        install_hook(dir.path(), "pre-commit", "sleep 30");
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let err = crate::engine::git_cli::hooks::with_hook_timeout(
            std::time::Duration::from_secs(2),
            || GitWriter::commit_files(&repo_path(&dir), "never lands", &["tracked.txt".into()]),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}", err = err.message());
        assert_no_stale_index_lock_and_next_commit_lands(&dir);
    }

    /// R2-02 adversarial: a hook that has written far more than a pipe holds
    /// (git relays hook output to stderr) and is cancelled mid-sleep leaves no
    /// lock behind, and the next commit lands first try.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_commit_whose_hook_flooded_leaves_no_index_lock() {
        let dir = init_repo_with_commit();
        let marker = dir.path().join(".git/hook-started");
        install_hook(
            dir.path(),
            "pre-commit",
            &format!(
                "touch '{}'\nhead -c 100000 /dev/zero | tr '\\0' x >&2\nsleep 30",
                marker.display()
            ),
        );
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let canonical = dir.path().canonicalize().unwrap();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !marker.exists() {
                assert!(std::time::Instant::now() < deadline, "hook never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Let the hook fill its pipe and block before the cancel lands.
            std::thread::sleep(std::time::Duration::from_millis(300));
            crate::engine::git_cli::cancel_hooked_git(&canonical)
        });
        let err = GitWriter::commit_files(&repo_path(&dir), "never lands", &["tracked.txt".into()])
            .unwrap_err();
        assert_eq!(canceller.join().unwrap(), 1, "one run was in flight");
        assert!(
            crate::engine::git_cli::is_hooked_git_cancelled(err.message()),
            "{err}",
            err = err.message()
        );
        assert_no_stale_index_lock_and_next_commit_lands(&dir);
    }

    /// R2-02 adversarial: the same flood, stopped by the hook deadline, with a
    /// hook that traps the ask and keeps writing.
    #[cfg(unix)]
    #[test]
    fn a_deadline_commit_whose_hook_traps_term_and_floods_leaves_no_index_lock() {
        let dir = init_repo_with_commit();
        install_hook(
            dir.path(),
            "pre-commit",
            "trap '' TERM\nwhile :; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx >&2; done",
        );
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let err = crate::engine::git_cli::hooks::with_hook_timeout(
            std::time::Duration::from_secs(2),
            || GitWriter::commit_files(&repo_path(&dir), "never lands", &["tracked.txt".into()]),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}", err = err.message());
        assert_no_stale_index_lock_and_next_commit_lands(&dir);
    }

    /// Overrides any global identity with an empty one, which git refuses
    /// to commit under, so the repository has no usable identity at all.
    fn blank_identity(dir: &std::path::Path) {
        git_ok(dir, &["config", "user.name", ""]);
        git_ok(dir, &["config", "user.email", ""]);
    }

    /// Every `git config --get` child recorded for `repo` so far.
    fn config_get_spawns(repo: &std::path::Path) -> usize {
        crate::engine::process::spawn_log::spawns_in(repo)
            .iter()
            .filter(|argv| {
                argv.iter().any(|arg| arg == "config") && argv.iter().any(|arg| arg == "--get")
            })
            .count()
    }

    /// F-8: a commit used to ask git for each identity key one process at a
    /// time (up to four `config --get`), with the whole listing already cached.
    /// The identity now comes from that listing, so no `--get` child starts,
    /// and the answer is the one `--get` gave for every shape of key: the
    /// `author.*` pair outranking `user.*`, a blank `author.name` falling
    /// through, a blank `user.email` ending the search, and `EMAIL` read only
    /// when `user.email` is absent.
    #[test]
    fn identity_is_read_from_the_config_listing_without_config_get_children() {
        let dir = init_repo_with_commit();
        let repo = dir.path().canonicalize().unwrap();
        git_ok(&repo, &["config", "user.name", "Grace"]);
        git_ok(&repo, &["config", "user.email", "grace@example.org"]);
        git_ok(&repo, &["config", "author.name", ""]);
        let none = |_: &str| None;
        let before = config_get_spawns(&repo);
        for _ in 0..3 {
            let identity = GitWriter::identity_with(&repo, &none).unwrap();
            assert_eq!(identity.name.as_deref(), Some("Grace"), "blank author.name");
            assert_eq!(identity.email.as_deref(), Some("grace@example.org"));
        }
        assert_eq!(
            config_get_spawns(&repo) - before,
            0,
            "identity must not spawn `git config --get`"
        );

        git_ok(&repo, &["config", "author.email", "ada@example.org"]);
        git_ok(&repo, &["config", "author.name", "Ada"]);
        let identity = GitWriter::identity_with(&repo, &none).unwrap();
        assert_eq!(identity.name.as_deref(), Some("Ada"));
        assert_eq!(identity.email.as_deref(), Some("ada@example.org"));

        assert_eq!(config_get_spawns(&repo) - before, 0);
    }

    /// Every `git config --list` child recorded for `repo` so far.
    fn config_list_spawns(repo: &std::path::Path) -> usize {
        crate::engine::process::spawn_log::spawns_in(repo)
            .iter()
            .filter(|argv| {
                argv.iter().any(|arg| arg == "config") && argv.iter().any(|arg| arg == "--list")
            })
            .count()
    }

    /// A repository whose identity comes from a file pulled in by
    /// `include.path` (the shape of a work `includeIf`), blank everywhere
    /// else. The cache stamps `.git/config` and the user's config files, not
    /// the included one, and does not trust a stamp younger than its racy
    /// window, so the config sits for longer than that before the cache is
    /// warmed.
    fn repo_with_included_identity() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = init_repo_with_commit();
        let repo = dir.path().canonicalize().unwrap();
        blank_identity(&repo);
        let included = repo.join(".git").join("identity.inc");
        std::fs::write(
            &included,
            "[user]\n\tname = Included\n\temail = included@example.org\n",
        )
        .unwrap();
        // Appended after the blank `user.*`, so the included values win.
        git_ok(&repo, &["config", "include.path", "identity.inc"]);
        std::thread::sleep(std::time::Duration::from_secs(4));
        (dir, repo, included)
    }

    /// F-8, the gate: the refusal decision reads the effective config
    /// straight from git, in one `config --list` and no `config --get`. A
    /// cached listing cannot be trusted with it (see the next test).
    #[test]
    fn the_commit_gate_reads_identity_in_one_config_list_and_no_config_get() {
        let (_dir, repo, _included) = repo_with_included_identity();
        GitWriter::require_identity(&repo).expect("the included identity is set");
        let (gets, lists) = (config_get_spawns(&repo), config_list_spawns(&repo));
        for _ in 0..3 {
            GitWriter::require_identity(&repo).unwrap();
        }
        assert_eq!(config_get_spawns(&repo) - gets, 0, "no `config --get`");
        assert_eq!(
            config_list_spawns(&repo) - lists,
            3,
            "one `config --list` per check, even with a warm cache"
        );
    }

    /// The defect: the cached snapshot does not see an included file change,
    /// so a commit within the cache's life of the user removing their identity
    /// from it was let through, and git recorded a host-derived address.
    #[test]
    fn a_commit_is_refused_when_the_included_identity_is_removed_while_the_cache_is_warm() {
        let (_dir, repo, included) = repo_with_included_identity();
        GitWriter::require_identity(&repo).expect("the included identity is set");
        // Warm the cached listing the display path reads.
        let none = |_: &str| None;
        assert_eq!(
            GitWriter::identity_with(&repo, &none)
                .unwrap()
                .email
                .as_deref(),
            Some("included@example.org")
        );
        std::fs::write(&included, "[user]\n").unwrap();
        let refused =
            GitWriter::require_identity(&repo).expect_err("no identity is configured any more");
        assert!(
            refused.message().starts_with(IDENTITY_MISSING),
            "{}",
            refused.message()
        );
    }

    /// The `user.email` rules over a listing, without the machine's own
    /// configuration in the way: blank ends the search, absent reaches EMAIL.
    #[test]
    fn identity_from_a_listing_keeps_blank_and_absent_apart() {
        let email_env = |key: &str| (key == "EMAIL").then(|| "env@example.org".to_string());
        let listing = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let blank = GitWriter::identity_from_config(&listing(&[("user.email", "")]), &email_env);
        assert_eq!(blank.email, None, "a blank user.email ends the search");
        let absent = GitWriter::identity_from_config(&listing(&[]), &email_env);
        assert_eq!(absent.email.as_deref(), Some("env@example.org"));
        let author = GitWriter::identity_from_config(
            &listing(&[("author.email", "a@x.org"), ("user.email", "u@x.org")]),
            &email_env,
        );
        assert_eq!(author.email.as_deref(), Some("a@x.org"));
        let valueless = GitWriter::identity_from_config(&listing(&[("user.name", "")]), &email_env);
        assert_eq!(valueless.name, None, "a name set to nothing is no name");
    }

    #[test]
    fn identity_honours_each_author_variable_over_config_like_git_var() {
        let dir = init_repo_with_commit();
        blank_identity(dir.path());
        let none = |_: &str| None;
        assert_eq!(
            GitWriter::identity_with(dir.path(), &none).unwrap(),
            GitIdentity {
                name: None,
                email: None
            }
        );
        let author_only = |key: &str| (key == "GIT_AUTHOR_NAME").then(|| "Ada".to_string());
        assert_eq!(
            GitWriter::identity_with(dir.path(), &author_only)
                .unwrap()
                .name
                .as_deref(),
            Some("Ada"),
            "GIT_AUTHOR_NAME alone is honoured, as `git var GIT_AUTHOR_IDENT` has it"
        );
        git_ok(dir.path(), &["config", "user.name", "Grace"]);
        assert_eq!(
            GitWriter::identity_with(dir.path(), &author_only)
                .unwrap()
                .name
                .as_deref(),
            Some("Ada"),
            "the environment wins over configuration"
        );
        assert_eq!(
            GitWriter::identity_with(dir.path(), &none)
                .unwrap()
                .name
                .as_deref(),
            Some("Grace"),
            "without the environment, configuration answers"
        );
        let committer_only = |key: &str| (key == "GIT_COMMITTER_NAME").then(|| "Bob".to_string());
        assert_eq!(
            GitWriter::identity_with(dir.path(), &committer_only)
                .unwrap()
                .name
                .as_deref(),
            Some("Grace"),
            "the committer variable does not answer for the author"
        );
    }

    /// Each case sets author/user config and the environment, then compares
    /// `identity()` with what the real `git var GIT_AUTHOR_IDENT` does with the
    /// same inputs: the same name and address when git answers (an empty
    /// address, which git prints as `<>`, is "no email" here), and an incomplete
    /// identity when git refuses. The committer variables are unset throughout.
    /// Cases that would reach git's host-derived fallback are left out.
    #[test]
    fn identity_matches_git_var_author_ident_across_env_and_config_combinations() {
        type Pairs = &'static [(&'static str, &'static str)];
        // (label, config, environment)
        let cases: &[(&str, Pairs, Pairs)] = &[
            (
                "user only",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[],
            ),
            (
                "author.name over user.*",
                &[
                    ("author.name", "A"),
                    ("user.name", "U"),
                    ("user.email", "u@x"),
                ],
                &[],
            ),
            (
                "author.* over user.*",
                &[
                    ("author.name", "A"),
                    ("author.email", "a@x"),
                    ("user.name", "U"),
                    ("user.email", "u@x"),
                ],
                &[],
            ),
            (
                "author.* alone",
                &[("author.name", "A"), ("author.email", "a@x")],
                &[],
            ),
            (
                "env over author.* and user.*",
                &[
                    ("author.name", "A"),
                    ("author.email", "a@x"),
                    ("user.name", "U"),
                    ("user.email", "u@x"),
                ],
                &[("GIT_AUTHOR_NAME", "E"), ("GIT_AUTHOR_EMAIL", "e@x")],
            ),
            (
                "env name alone",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_NAME", "E")],
            ),
            (
                "env email alone",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_EMAIL", "e@x")],
            ),
            (
                "env name set empty is refused, config is not consulted",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_NAME", "")],
            ),
            (
                "env name whitespace is refused",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_NAME", "  ")],
            ),
            (
                "env email set empty is `<>`, config is not consulted",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_EMAIL", "")],
            ),
            (
                "env email whitespace is `<>`",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("GIT_AUTHOR_EMAIL", "  ")],
            ),
            (
                "env email empty beats EMAIL",
                &[("user.name", "U")],
                &[("GIT_AUTHOR_EMAIL", ""), ("EMAIL", "m@x")],
            ),
            (
                "EMAIL alone supplies the address",
                &[("user.name", "U")],
                &[("EMAIL", "m@x")],
            ),
            (
                "user.email beats EMAIL",
                &[("user.name", "U"), ("user.email", "u@x")],
                &[("EMAIL", "m@x")],
            ),
            (
                "author.email beats EMAIL",
                &[("user.name", "U"), ("author.email", "a@x")],
                &[("EMAIL", "m@x")],
            ),
            (
                "empty author.name falls through to user.name",
                &[
                    ("author.name", ""),
                    ("user.name", "U"),
                    ("user.email", "u@x"),
                ],
                &[],
            ),
            (
                "empty author.email falls through to user.email",
                &[
                    ("author.email", ""),
                    ("user.name", "U"),
                    ("user.email", "u@x"),
                ],
                &[],
            ),
            (
                "empty user.name is refused",
                &[("user.name", ""), ("user.email", "u@x")],
                &[],
            ),
            (
                "whitespace user.name is refused",
                &[("user.name", "  "), ("user.email", "u@x")],
                &[],
            ),
            (
                "empty user.email is `<>`",
                &[("user.name", "U"), ("user.email", "")],
                &[],
            ),
        ];
        let serial = crate::test_support::env::env_serial();
        for (label, config, env) in cases {
            let dir = init_repo_with_commit();
            for (key, value) in *config {
                git_ok(dir.path(), &["config", key, value]);
            }
            // An empty home and no system config: a key a case leaves out is
            // genuinely absent, for both `git var` and the engine's git (which
            // reads `$HOME/.gitconfig`), not filled in by the test machine.
            let empty_home = tempfile::tempdir().unwrap();
            let _isolated = crate::test_support::env::bind_env(&serial)
                .set("HOME", empty_home.path())
                .set("GIT_CONFIG_NOSYSTEM", "1")
                .remove("GIT_CONFIG_GLOBAL")
                .remove("XDG_CONFIG_HOME");
            let lookup = |key: &str| {
                env.iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            };
            let mut git = std::process::Command::new("git");
            git.args(["var", "GIT_AUTHOR_IDENT"])
                .current_dir(dir.path())
                .env_remove("EMAIL")
                .env_remove("GIT_COMMITTER_NAME")
                .env_remove("GIT_COMMITTER_EMAIL")
                .env_remove("GIT_AUTHOR_NAME")
                .env_remove("GIT_AUTHOR_EMAIL");
            for (key, value) in *env {
                git.env(key, value);
            }
            let out = git.output_locked().expect("git var");
            let ours = GitWriter::identity_with(dir.path(), &lookup).unwrap();
            if out.status.success() {
                let line = String::from_utf8_lossy(&out.stdout);
                let (name, rest) = line.split_once(" <").expect("ident shape");
                let email = rest.split_once('>').expect("ident shape").0;
                assert_eq!(ours.name.as_deref(), Some(name), "{label}: {line}");
                assert_eq!(
                    ours.email.as_deref(),
                    (!email.is_empty()).then_some(email),
                    "{label}: {line}"
                );
            } else {
                assert!(
                    ours.name.is_none(),
                    "{label}: git var refused ({}), identity() has a name: {ours:?}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }
    }

    #[test]
    fn a_commit_without_an_identity_is_refused_before_git_runs_and_setting_one_fixes_it() {
        for key in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
            assert!(
                std::env::var_os(key).is_none(),
                "this test needs an environment without {key}"
            );
        }
        let dir = init_repo_with_commit();
        blank_identity(dir.path());
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "new\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        let before = head_oid(&dir);
        for err in [
            GitWriter::commit(&repo_path(&dir), "no identity", false).unwrap_err(),
            GitWriter::quick_commit(&repo_path(&dir), "no identity").unwrap_err(),
            GitWriter::commit_files(&repo_path(&dir), "no identity", &["new.txt".into()])
                .unwrap_err(),
        ] {
            assert!(
                err.message().starts_with(IDENTITY_MISSING),
                "{err}",
                err = err.message()
            );
            assert!(err.contains("user.name"), "{err}", err = err.message());
        }
        // The kind the commit box reads comes out of the command seam typed,
        // from the producer, with the text unchanged.
        let typed = crate::ipc_error::run_command(|| {
            GitWriter::commit(&repo_path(&dir), "no identity", false)
        })
        .unwrap_err();
        assert_eq!(typed.kind, crate::ipc_error::IpcErrorKind::IdentityMissing);
        assert!(typed.message.starts_with(IDENTITY_MISSING), "{typed}");
        assert_eq!(head_oid(&dir), before);
        let staged = git_text(dir.path(), &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(
            staged.trim(),
            "tracked.txt",
            "quick commit must not have run `add`"
        );

        assert!(
            GitWriter::set_identity(&repo_path(&dir), "  ", "a@b", IdentityScope::Repo).is_err()
        );
        assert!(GitWriter::set_identity(
            &repo_path(&dir),
            "Ada",
            "not-an-email",
            IdentityScope::Repo
        )
        .is_err());
        let identity = GitWriter::set_identity(
            &repo_path(&dir),
            " Ada Lovelace ",
            "ada@gitpulse.dev",
            IdentityScope::Repo,
        )
        .unwrap();
        assert_eq!(identity.name.as_deref(), Some("Ada Lovelace"));
        GitWriter::commit(&repo_path(&dir), "with identity", false).unwrap();
        let author = git_text(dir.path(), &["log", "-1", "--format=%an <%ae>"]).unwrap();
        assert_eq!(author.trim(), "Ada Lovelace <ada@gitpulse.dev>");
    }

    #[test]
    fn identity_argv_writes_the_chosen_scope_only() {
        let [name, email] = GitWriter::identity_argv(IdentityScope::Global, "Ada", "a@b.dev");
        assert_eq!(name, ["git", "config", "--global", "user.name", "Ada"]);
        assert_eq!(
            email,
            ["git", "config", "--global", "user.email", "a@b.dev"]
        );
        let [name, _] = GitWriter::identity_argv(IdentityScope::Repo, "Ada", "a@b.dev");
        assert_eq!(name[2], "--local");
    }

    /// A repository with `feature` two commits ahead of `main`, on `main`.
    fn feature_ahead() -> tempfile::TempDir {
        let dir = init_repo_with_commit();
        git_in(dir.path(), &["checkout", "-q", "-b", "feature"]);
        write_commit(&dir, "a.txt", "a\n", "feature one");
        write_commit(&dir, "b.txt", "b\n", "feature two");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        dir
    }

    fn parents_of_head(dir: &tempfile::TempDir) -> usize {
        git_text(dir.path(), &["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap()
            .split_whitespace()
            .count()
            - 1
    }

    #[test]
    fn merge_modes_run_the_argv_the_gate_was_shown() {
        assert_eq!(
            GitWriter::merge_argv("f", MergeMode::Default),
            ["merge", "--no-edit", "f"]
        );
        assert_eq!(
            GitWriter::merge_argv("f", MergeMode::FfOnly),
            ["merge", "--ff-only", "--no-edit", "f"]
        );
        assert_eq!(
            GitWriter::merge_argv("f", MergeMode::NoFf),
            ["merge", "--no-ff", "--no-edit", "f"]
        );
        assert_eq!(
            GitWriter::merge_argv("f", MergeMode::Squash),
            ["merge", "--squash", "f"]
        );
        assert_eq!(
            crate::engine::worktree::merge_teardown_argv("f", true),
            GitWriter::merge_argv("f", MergeMode::Squash),
            "worktree teardown squashes through the same path"
        );
    }

    #[test]
    fn no_ff_records_a_merge_commit_where_a_fast_forward_was_possible() {
        let dir = feature_ahead();
        let mut asked = Vec::new();
        GitWriter::merge_branch(&repo_path(&dir), "feature", MergeMode::NoFf, &mut |args| {
            asked.push(args.join(" "));
            Ok(())
        })
        .unwrap();
        assert_eq!(asked, ["merge --no-ff --no-edit feature"]);
        assert_eq!(parents_of_head(&dir), 2);
    }

    #[test]
    fn squash_merges_into_one_commit_and_asks_the_gate_about_each_step() {
        let dir = feature_ahead();
        let before = head_oid(&dir);
        let mut asked = Vec::new();
        let output = GitWriter::merge_branch(
            &repo_path(&dir),
            "feature",
            MergeMode::Squash,
            &mut |args| {
                asked.push(args.join(" "));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            asked,
            [
                "merge --squash feature",
                "commit -m Merge branch 'feature' (squashed)"
            ]
        );
        assert!(output.contains("Squashed feature"), "{output}");
        assert_eq!(parents_of_head(&dir), 1, "a squash has no merge parent");
        assert_eq!(
            git_text(dir.path(), &["rev-parse", "HEAD~1"])
                .unwrap()
                .trim(),
            before
        );
        assert!(dir.path().join("a.txt").exists() && dir.path().join("b.txt").exists());

        let refused =
            GitWriter::merge_branch(&repo_path(&dir), "feature", MergeMode::Squash, &mut |_| {
                Err("policy: no".into())
            })
            .unwrap_err();
        assert_eq!(refused, "policy: no");
    }

    fn rebase(yes: bool) -> PullOptions {
        PullOptions {
            rebase: Some(yes),
            ..PullOptions::default()
        }
    }

    #[test]
    fn pull_argv_names_the_rebase_choice_and_never_a_branch_without_a_remote() {
        assert_eq!(
            GitWriter::pull_argv(None, None, PullOptions::default()),
            ["pull"]
        );
        assert_eq!(
            GitWriter::pull_argv(None, None, rebase(true)),
            ["pull", "--rebase"]
        );
        assert_eq!(
            GitWriter::pull_argv(Some("origin"), Some("main"), rebase(false)),
            ["pull", "--no-rebase", "origin", "main"]
        );
        assert_eq!(
            GitWriter::pull_argv(None, Some("main"), PullOptions::default()),
            ["pull"],
            "git would read a lone branch as a remote"
        );
    }

    #[test]
    fn a_pull_plan_carries_ff_only_and_autostash_and_refuses_ff_only_with_a_strategy() {
        let dir = init_repo_with_commit();
        git_ok(dir.path(), &["remote", "add", "origin", "/nonexistent/o"]);
        let path = repo_path(&dir);
        let ff_only = PullOptions {
            ff_only: true,
            autostash: true,
            ..PullOptions::default()
        };
        assert_eq!(
            GitWriter::plan_pull(&path, Some("origin"), Some("main"), ff_only).unwrap(),
            ["pull", "--ff-only", "--autostash", "origin", "main"]
        );
        let autostash = PullOptions {
            autostash: true,
            ..rebase(true)
        };
        assert_eq!(
            GitWriter::plan_pull(&path, None, None, autostash).unwrap(),
            ["pull", "--rebase", "--autostash"]
        );
        for yes in [true, false] {
            let both = PullOptions {
                ff_only: true,
                ..rebase(yes)
            };
            let err = GitWriter::plan_pull(&path, None, None, both).unwrap_err();
            assert!(
                err.message().contains("fast-forward only"),
                "{}",
                err.message()
            );
        }
    }

    #[test]
    fn a_fast_forward_only_pull_refuses_a_diverged_branch_and_moves_a_plain_one() {
        let (local, _origin) = diverged_clone();
        let path = repo_path(&local);
        // It holds whatever the person's own settings say.
        git_ok(local.path(), &["config", "pull.rebase", "true"]);
        let ff_only = PullOptions {
            ff_only: true,
            ..PullOptions::default()
        };
        let head = || git_text(local.path(), &["rev-parse", "HEAD"]).unwrap();
        let mine = head();
        assert!(GitWriter::pull(&path, None, None, ff_only).is_err());
        assert_eq!(head(), mine, "a diverged branch must not move");

        git_ok(local.path(), &["reset", "-q", "--hard", "HEAD~1"]);
        GitWriter::pull(&path, None, None, ff_only).unwrap();
        assert!(local.path().join("theirs.txt").exists());
        assert_eq!(parents_of_head(&local), 1);
    }

    /// Git exits with success when the changes it set aside do not go back.
    #[test]
    fn an_autostash_pull_puts_changes_back_or_says_that_they_are_in_the_stash() {
        for conflicting in [false, true] {
            let (local, _origin) = diverged_clone();
            let path = repo_path(&local);
            git_ok(local.path(), &["reset", "-q", "--hard", "HEAD~1"]);
            let name = if conflicting { "theirs.txt" } else { "own.txt" };
            std::fs::write(local.path().join(name), "not committed\n").unwrap();
            git_ok(local.path(), &["add", name]);

            let options = PullOptions {
                ff_only: true,
                autostash: true,
                ..PullOptions::default()
            };
            let output = GitWriter::pull(&path, None, None, options).unwrap();
            assert_eq!(output.ends_with(AUTOSTASH_KEPT), conflicting, "{output}");
            let stashes = git_text(local.path(), &["stash", "list"]).unwrap();
            assert_eq!(stashes.lines().count(), usize::from(conflicting));
            assert_eq!(parents_of_head(&local), 1);
            if !conflicting {
                let text = std::fs::read_to_string(local.path().join(name)).unwrap();
                assert_eq!(text.trim_end(), "not committed");
            }
        }
    }

    /// `local` is a clone of a bare `origin`; `other` pushed one commit there.
    fn diverged_clone() -> (tempfile::TempDir, tempfile::TempDir) {
        let seed = init_repo_with_commit();
        let origin = tempfile::TempDir::new().unwrap();
        git_ok(
            origin.path(),
            &["clone", "-q", "--bare", &repo_path(&seed), "."],
        );
        let local = tempfile::TempDir::new().unwrap();
        git_ok(
            local.path(),
            &["clone", "-q", &origin.path().to_string_lossy(), "."],
        );
        configure_identity(local.path());
        crate::test_support::trust_repo(local.path());
        let other = tempfile::TempDir::new().unwrap();
        git_ok(
            other.path(),
            &["clone", "-q", &origin.path().to_string_lossy(), "."],
        );
        configure_identity(other.path());
        std::fs::write(other.path().join("theirs.txt"), "theirs\n").unwrap();
        git_ok(other.path(), &["add", "theirs.txt"]);
        git_ok(other.path(), &["commit", "-q", "-m", "theirs"]);
        git_ok(other.path(), &["push", "-q", "origin", "HEAD"]);
        std::fs::write(local.path().join("mine.txt"), "mine\n").unwrap();
        git_ok(local.path(), &["add", "mine.txt"]);
        git_ok(local.path(), &["commit", "-q", "-m", "mine"]);
        (local, origin)
    }

    /// Pull on a branch that is not checked out used to run a bare `git pull`,
    /// which merged HEAD's upstream into HEAD and left the named branch behind.
    #[test]
    fn pulling_another_branch_fast_forwards_it_and_leaves_head_alone() {
        let (local, _origin) = diverged_clone();
        let path = repo_path(&local);
        let trunk = git_text(local.path(), &["branch", "--show-current"]).unwrap();
        let trunk = trunk.trim();
        git_ok(local.path(), &["branch", "mine-kept"]);
        git_ok(local.path(), &["checkout", "-q", "-b", "work"]);
        git_ok(local.path(), &["branch", "-f", trunk, "HEAD~1"]);
        let head = git_text(local.path(), &["rev-parse", "HEAD"]).unwrap();

        assert_eq!(
            GitWriter::plan_pull(&path, None, Some(trunk), PullOptions::default()).unwrap(),
            [
                "fetch".to_string(),
                "origin".to_string(),
                format!("refs/heads/{trunk}:refs/heads/{trunk}"),
            ]
        );
        GitWriter::pull(&path, None, Some(trunk), PullOptions::default()).unwrap();
        let rev = |name: &str| git_text(local.path(), &["rev-parse", name]).unwrap();
        assert_eq!(rev(trunk), rev(&format!("refs/remotes/origin/{trunk}")));
        assert_eq!(rev("HEAD"), head, "HEAD must not move");
        assert!(!local.path().join("theirs.txt").exists());

        // Diverged: refused, not forced. No upstream: refused, not guessed.
        git_ok(local.path(), &["branch", "-f", trunk, "mine-kept"]);
        assert!(GitWriter::pull(&path, None, Some(trunk), PullOptions::default()).is_err());
        assert_eq!(rev(trunk), rev("mine-kept"));
        let err = GitWriter::plan_pull(&path, None, Some("mine-kept"), PullOptions::default())
            .unwrap_err();
        assert!(err.message().contains("no upstream"), "{}", err.message());

        // The checked-out branch still takes git's own pull.
        assert_eq!(
            GitWriter::plan_pull(&path, None, Some("work"), PullOptions::default()).unwrap(),
            ["pull"]
        );
    }

    /// Moving a branch another worktree has checked out would leave that worktree
    /// showing the update as changes to undo.
    #[test]
    fn pulling_a_branch_another_worktree_has_checked_out_is_refused() {
        let (local, _origin) = diverged_clone();
        let path = repo_path(&local);
        let trunk = git_text(local.path(), &["branch", "--show-current"]).unwrap();
        let trunk = trunk.trim();
        git_ok(local.path(), &["checkout", "-q", "-b", "work"]);
        git_ok(local.path(), &["branch", "-f", trunk, "HEAD~1"]);
        let parent = tempfile::tempdir().unwrap();
        let other = parent.path().join("other");
        git_ok(
            local.path(),
            &["worktree", "add", "-q", other.to_str().unwrap(), trunk],
        );
        let before = git_text(&other, &["rev-parse", "HEAD"]).unwrap();

        let err = GitWriter::pull(&path, None, Some(trunk), PullOptions::default()).unwrap_err();
        assert!(err.message().contains("checked out"), "{}", err.message());
        assert_eq!(git_text(&other, &["rev-parse", "HEAD"]).unwrap(), before);
        assert_eq!(git_text(&other, &["status", "--porcelain"]).unwrap(), "");

        // There it is an ordinary pull.
        GitWriter::pull(
            other.to_str().unwrap(),
            None,
            Some(trunk),
            PullOptions::default(),
        )
        .unwrap();
        assert_ne!(git_text(&other, &["rev-parse", "HEAD"]).unwrap(), before);
    }

    #[test]
    fn pull_with_rebase_replays_local_commits_without_a_merge() {
        let (local, _origin) = diverged_clone();
        // Unset in the repository. The suite runs git with `GIT_CONFIG_NOSYSTEM`,
        // so the system config (Git for Windows' installer writes
        // `pull.rebase=false` there) is not consulted either: nothing answers.
        assert_eq!(
            GitWriter::pull_rebase_config(&repo_path(&local)).unwrap(),
            None
        );
        GitWriter::pull(&repo_path(&local), None, None, rebase(true)).unwrap();
        assert_eq!(parents_of_head(&local), 1, "rebased, not merged");
        let log = git_text(local.path(), &["log", "--format=%s", "-3"]).unwrap();
        assert_eq!(log.lines().collect::<Vec<_>>(), ["mine", "theirs", "init"]);
        git_ok(local.path(), &["config", "pull.rebase", "merges"]);
        assert_eq!(
            GitWriter::pull_rebase_config(&repo_path(&local))
                .unwrap()
                .as_deref(),
            Some("merges")
        );
    }

    #[test]
    fn stash_with_paths_sets_aside_only_the_selection() {
        let dir = init_repo_with_commit();
        write_commit(&dir, "other.txt", "base\n", "other");
        std::fs::write(dir.path().join("tracked.txt"), "stash me\n").unwrap();
        std::fs::write(dir.path().join("other.txt"), "keep me\n").unwrap();
        // A file whose name is a glob. `*` is not a legal Windows filename
        // (creating it is OS error 123), but a character class is.
        let glob = if cfg!(windows) { "[tk]" } else { "*" };
        std::fs::write(dir.path().join(glob), "literal glob\n").unwrap();
        let options = StashSaveOptions {
            paths: vec!["tracked.txt".into(), glob.into(), "tracked.txt".into()],
            ..StashSaveOptions::default()
        };
        assert_eq!(
            options.argv(Some("part")),
            [
                "git",
                "stash",
                "push",
                "-u",
                "-m",
                "part",
                "--",
                ":(literal)tracked.txt",
                format!(":(literal){glob}").as_str()
            ]
        );
        GitWriter::stash_save_with(&repo_path(&dir), Some("part"), options).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tracked.txt")).unwrap(),
            "base\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("other.txt")).unwrap(),
            "keep me\n"
        );
        assert!(
            !dir.path().join(glob).exists(),
            "the literal `{glob}` file was stashed"
        );

        let escape = StashSaveOptions {
            paths: vec!["../outside".into()],
            ..StashSaveOptions::default()
        };
        assert!(GitWriter::stash_save_with(&repo_path(&dir), None, escape).is_err());
        let huge = StashSaveOptions {
            paths: (0..2000).map(|i| format!("file-number-{i}.txt")).collect(),
            ..StashSaveOptions::default()
        };
        let err = GitWriter::stash_save_with(&repo_path(&dir), None, huge).unwrap_err();
        assert!(
            err.contains("too long to stash in one command"),
            "{err}",
            err = err.message()
        );
    }

    #[test]
    fn clone_progress_reads_git_phases_and_ignores_diagnostics() {
        let parse = CloneProgress::parse;
        assert_eq!(
            parse("Receiving objects:  45% (450/1000), 1.20 MiB | 2.00 MiB/s"),
            Some(CloneProgress {
                phase: "Receiving objects".into(),
                percent: Some(45)
            })
        );
        assert_eq!(
            parse("remote: Counting objects: 100% (12/12), done."),
            Some(CloneProgress {
                phase: "Counting objects".into(),
                percent: Some(100)
            })
        );
        assert_eq!(
            parse("Cloning into '/tmp/x'..."),
            Some(CloneProgress {
                phase: "Cloning".into(),
                percent: None
            })
        );
        assert_eq!(parse("fatal: repository 'x' does not exist"), None);
        assert_eq!(parse("warning: --depth is ignored in local clones"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn a_clone_skips_lfs_smudge_only_when_asked() {
        assert!(CloneOptions::default().child_env().is_empty());
        let options = CloneOptions {
            skip_lfs_smudge: true,
            ..CloneOptions::default()
        };
        assert_eq!(options.child_env(), vec![("GIT_LFS_SKIP_SMUDGE", "1")]);
        // The option is not part of git's argv: it travels as environment.
        assert_eq!(options.argv(), CloneOptions::default().argv());
    }

    #[test]
    fn clone_options_shallow_branch_and_progress() {
        let src = init_repo_with_commit();
        write_commit(&src, "two.txt", "2\n", "two");
        git_in(src.path(), &["branch", "side"]);
        write_commit(&src, "three.txt", "3\n", "three");
        let parent = tempfile::TempDir::new().unwrap();
        let url = format!("file://{}", src.path().display());
        let options = CloneOptions {
            branch: Some("side".into()),
            depth: Some(1),
            recurse_submodules: false,
            ..CloneOptions::default()
        };
        let mut seen = Vec::new();
        let cloned = GitWriter::clone_repo_with(
            &url,
            parent.path().join("shallow").to_str().unwrap(),
            &options,
            &mut |progress| seen.push(progress.clone()),
        )
        .unwrap();
        let cloned = Path::new(&cloned);
        assert_eq!(
            git_text(cloned, &["rev-list", "--count", "HEAD"])
                .unwrap()
                .trim(),
            "1",
            "depth 1"
        );
        assert_eq!(
            git_text(cloned, &["rev-parse", "--abbrev-ref", "HEAD"])
                .unwrap()
                .trim(),
            "side"
        );
        assert!(!cloned.join("three.txt").exists());
        assert!(
            seen.iter().any(|p| p.percent.is_some()),
            "progress was streamed: {seen:?}"
        );
        for window in seen.windows(2) {
            assert_ne!(window[0], window[1], "unchanged progress is not resent");
        }
        assert!(CloneOptions {
            depth: Some(0),
            ..CloneOptions::default()
        }
        .validate()
        .is_err());
        assert!(CloneOptions {
            branch: Some("-x".into()),
            ..CloneOptions::default()
        }
        .validate()
        .is_err());
        assert_eq!(
            CloneOptions {
                recurse_submodules: true,
                ..CloneOptions::default()
            }
            .argv(),
            ["clone", "--progress", "--recurse-submodules", "--"]
        );
        let missing = GitWriter::clone_repo_with(
            &format!("file://{}/nope", parent.path().display()),
            parent.path().join("missing").to_str().unwrap(),
            &CloneOptions::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            missing.contains("fatal:"),
            "the diagnosis survives: {missing}",
            missing = missing.message()
        );
    }

    #[test]
    fn init_repo_makes_a_plain_folder_a_repository_and_refuses_it_twice() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path().join("notes");
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.to_str().unwrap();
        let before = validate_repo(folder).unwrap_err();
        assert_eq!(before.kind(), IpcErrorKind::NotAGitRepository, "{before:?}");

        let made = GitWriter::init_repo(folder).unwrap();
        assert!(Path::new(&made).join(".git").is_dir());

        let again = GitWriter::init_repo(folder).unwrap_err();
        assert!(again.contains("Already a Git repository"), "{again:?}");
    }

    #[test]
    fn init_repo_refuses_a_folder_inside_a_repository_and_paths_it_cannot_use() {
        let outer = init_repo_with_commit();
        let nested = outer.path().join("docs").join("deep");
        std::fs::create_dir_all(&nested).unwrap();
        let err = GitWriter::init_repo(nested.to_str().unwrap()).unwrap_err();
        assert!(err.contains("is inside the Git repository at"), "{err:?}");
        assert!(!nested.join(".git").exists());

        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("plain.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(GitWriter::init_repo(file.to_str().unwrap()).is_err());
        assert!(GitWriter::init_repo(dir.path().join("missing").to_str().unwrap()).is_err());
        assert!(GitWriter::init_repo("relative/folder").is_err());
        assert!(GitWriter::init_repo("").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn init_repo_refuses_a_symlink_and_a_folder_everyone_can_write_to() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = GitWriter::init_repo(link.to_str().unwrap()).unwrap_err();
        assert!(err.contains("symlink"), "{err:?}");

        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = GitWriter::init_repo(real.to_str().unwrap()).unwrap_err();
        assert!(err.contains("Every account"), "{err:?}");
        assert!(!real.join(".git").exists());
    }

    #[test]
    fn clone_preview_names_the_folder_and_what_would_stop_the_clone() {
        let dir = tempfile::TempDir::new().unwrap();
        let parent = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let parent_text = parent.to_str().unwrap();
        let url = "https://example.com/team/starter.git";
        let landing = parent.join("starter");
        let preview = || GitWriter::preview_clone_destination(url, parent_text).unwrap();

        let free = preview();
        assert_eq!(Path::new(&free.resolved_path), landing);
        assert_eq!(free.problem, None);
        let no_url = GitWriter::preview_clone_destination(" ", parent_text).unwrap();
        assert_eq!(Path::new(&no_url.resolved_path), parent);
        assert_eq!(no_url.problem, None);

        std::fs::create_dir(&landing).unwrap();
        let taken = preview().problem.unwrap();
        assert!(taken.starts_with("Already exists"), "{taken}");
        std::fs::create_dir(landing.join(".git")).unwrap();
        let cloned = preview().problem.unwrap();
        assert!(cloned.starts_with("Already cloned at"), "{cloned}");
        let inside = GitWriter::preview_clone_destination(url, landing.to_str().unwrap()).unwrap();
        assert_eq!(
            inside.problem.as_deref(),
            Some("Destination is already a Git repository")
        );

        let missing = parent.join("no").join("such");
        assert!(GitWriter::preview_clone_destination(url, missing.to_str().unwrap()).is_err());
    }

    #[test]
    fn default_clone_dir_prefers_the_last_one_that_still_exists() {
        let home = tempfile::TempDir::new().unwrap();
        let last = tempfile::TempDir::new().unwrap();
        let text = |path: &Path| {
            let resolved = crate::engine::process::canonicalize_plain(path).unwrap();
            Some(resolved.to_str().unwrap().to_string())
        };
        let pick = |used: Option<&str>| default_clone_dir_in(used, Some(home.path()));

        assert_eq!(pick(last.path().to_str()), text(last.path()));
        let gone = last.path().join("gone");
        assert_eq!(pick(gone.to_str()), text(home.path()));
        assert_eq!(pick(Some("relative")), text(home.path()));
        let projects = home.path().join("Projects");
        std::fs::create_dir(&projects).unwrap();
        assert_eq!(pick(None), text(&projects));
        assert_eq!(default_clone_dir_in(None, None), None);
        assert_eq!(default_clone_dir_in(None, Some(Path::new("/"))), None);
    }

    #[cfg(unix)]
    #[test]
    fn default_clone_dir_is_one_a_clone_accepts_when_projects_is_a_symlink() {
        let home = tempfile::TempDir::new().unwrap();
        let real = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(real.path(), home.path().join("Projects")).unwrap();

        let picked = default_clone_dir_in(None, Some(home.path())).unwrap();
        assert_eq!(Path::new(&picked), real.path().canonicalize().unwrap());
        let preview =
            GitWriter::preview_clone_destination("https://example.com/team/starter.git", &picked)
                .unwrap();
        assert_eq!(preview.problem, None);
    }

    /// What a clone into `parent` may leave there: nothing, once cancelled.
    fn entries_of(parent: &Path) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    }

    #[test]
    fn clone_cancelled_before_it_registered_never_starts() {
        let src = init_repo_with_commit();
        let parent = tempfile::TempDir::new().unwrap();
        let id = "clone-test-cancelled-early";
        assert!(!GitWriter::cancel_clone(id), "nothing is running yet");

        let clone = || {
            GitWriter::clone_repo_cancellable(
                src.path().to_str().unwrap(),
                parent.path().join("early").to_str().unwrap(),
                &CloneOptions::default(),
                Some(id),
                &mut |_| {},
            )
        };
        let err = clone().unwrap_err();
        assert_eq!(err.kind(), IpcErrorKind::RemoteCancelled, "{err:?}");
        assert!(entries_of(parent.path()).is_empty());

        // The request was spent on that clone; the next one runs.
        clone().unwrap();
        assert_eq!(entries_of(parent.path()), ["early"]);
    }

    #[test]
    fn clone_cancelled_while_git_runs_publishes_nothing_and_removes_staging() {
        let src = init_repo_with_commit();
        let parent = tempfile::TempDir::new().unwrap();
        let id = "clone-test-cancelled-midway";
        let url = format!("file://{}", src.path().display());
        let mut found = None;
        // Cancelled from git's first progress line, so git is running and the
        // clone is registered, with no sleep to guess at.
        let err = GitWriter::clone_repo_cancellable(
            &url,
            parent.path().join("midway").to_str().unwrap(),
            &CloneOptions::default(),
            Some(id),
            &mut |_| {
                found.get_or_insert_with(|| GitWriter::cancel_clone(id));
            },
        )
        .unwrap_err();
        assert_eq!(found, Some(true), "the running clone was found by its id");
        assert_eq!(err.kind(), IpcErrorKind::RemoteCancelled, "{err:?}");
        assert_eq!(err.message(), "Clone cancelled");
        assert!(entries_of(parent.path()).is_empty());
        assert!(
            !clone_cancels().lock().unwrap().contains_key(id),
            "unregistered"
        );
    }

    /// The quit path signals every registered clone, and the observer passes
    /// the flag to the runner. Works on its own map: signalling the shared one
    /// would cancel the clones of tests running beside this one.
    #[test]
    fn signalled_clones_are_cancelled_through_their_observer() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observer = CloneProgressObserver {
            pending: Vec::new(),
            last: None,
            sink: &mut |_| {},
            cancel: Arc::clone(&flag),
        };
        assert!(!observer.cancelled());
        let flags = CloneCancels::from([("a".to_string(), flag)]);
        assert_eq!(signal_clones(&flags), 1);
        assert!(observer.cancelled());
    }

    #[test]
    fn auto_fetch_fetches_skips_a_busy_repository_and_never_prunes() {
        assert!(!AUTO_FETCH_ARGV.contains(&"--prune"));
        let (local, _origin) = diverged_clone();
        let before = git_text(local.path(), &["rev-parse", "origin/main"]).unwrap();
        let canon = local.path().canonicalize().unwrap();
        {
            let lock = repo_mutation_lock(&canon);
            let _held = lock.lock().unwrap();
            let busy = GitWriter::auto_fetch(&repo_path(&local)).unwrap();
            assert!(matches!(busy, AutoFetchOutcome::Skipped { .. }), "{busy:?}");
            assert_eq!(
                git_text(local.path(), &["rev-parse", "origin/main"]).unwrap(),
                before,
                "a skipped fetch ran nothing"
            );
        }
        assert_eq!(
            GitWriter::auto_fetch(&repo_path(&local)).unwrap(),
            AutoFetchOutcome::Fetched
        );
        assert_ne!(
            git_text(local.path(), &["rev-parse", "origin/main"]).unwrap(),
            before
        );
    }

    /// Points `origin` at an upload-pack that marks its start and then says
    /// nothing, as a dropped VPN link does. Returns the marker.
    #[cfg(unix)]
    fn stall_origin(local: &tempfile::TempDir) -> std::path::PathBuf {
        let marker = local.path().join(".git/upload-pack-started");
        let script = local.path().join(".git/stalled-upload-pack");
        crate::test_support::write_git_script(
            &script,
            &format!(
                "#!/bin/sh\ntouch {}\nsleep 30\n",
                crate::test_support::sh_quote(&marker)
            ),
            true,
        );
        git_ok(
            local.path(),
            &[
                "config",
                "remote.origin.uploadpack",
                script.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(local.path());
        marker
    }

    /// Waits for `marker`, checks the hook cancel does not reach a fetch, then
    /// cancels it.
    #[cfg(unix)]
    fn cancel_fetch_once_started(
        local: &tempfile::TempDir,
        marker: std::path::PathBuf,
    ) -> std::thread::JoinHandle<(usize, usize)> {
        let canonical = local.path().canonicalize().unwrap();
        std::thread::spawn(move || {
            assert!(
                crate::test_support::wait_until(std::time::Duration::from_secs(20), || {
                    marker.exists()
                }),
                "fetch never started"
            );
            (
                crate::engine::git_cli::cancel_hooked_git(&canonical),
                crate::engine::git_cli::cancel_remote_git(&canonical),
            )
        })
    }

    /// A fetch stuck on the network holds the repository. The person can stop
    /// it, and the repository is free straight away.
    #[cfg(unix)]
    #[test]
    fn a_stalled_fetch_is_cancelled_and_frees_the_repository() {
        let (local, _origin) = diverged_clone();
        let canceller = cancel_fetch_once_started(&local, stall_origin(&local));
        let started = std::time::Instant::now();
        let err = GitWriter::fetch(&repo_path(&local), Some("origin")).unwrap_err();
        assert_eq!(canceller.join().unwrap(), (0, 1));
        assert_eq!(err.kind(), IpcErrorKind::RemoteCancelled, "{err:?}");
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(20)),
            "{err:?}"
        );
        let lock = repo_mutation_lock(&local.path().canonicalize().unwrap());
        assert!(lock.try_lock().is_ok(), "the repository is still held");
    }

    /// A timer must not put a password window in front of what the person is typing into: with
    /// the terminal question off, git still starts `core.askPass` for a remote that wants a
    /// credential. A fetch the person clicked may.
    #[cfg(unix)]
    #[test]
    fn an_unattended_fetch_never_starts_the_askpass_program() {
        let (local, _origin) = diverged_clone();
        let asked = local.path().join(".git/asked");
        let script = local.path().join(".git/askpass");
        crate::test_support::write_git_script(
            &script,
            &format!(
                "#!/bin/sh\ntouch {}\necho secret\n",
                crate::test_support::sh_quote(&asked)
            ),
            true,
        );
        // What git does for an https remote that wants a password, without a server: the
        // helper program asks git's own credential machinery, as git-remote-http does.
        let transport = local.path().join(".git/asking-upload-pack");
        crate::test_support::write_git_script(
            &transport,
            "#!/bin/sh\nprintf 'protocol=https\\nhost=example.invalid\\n\\n' | git credential fill >/dev/null 2>&1\nexec git upload-pack \"$@\"\n",
            true,
        );
        for (key, value) in [
            ("core.askPass", &script),
            ("remote.origin.uploadpack", &transport),
        ] {
            git_ok(local.path(), &["config", key, value.to_str().unwrap()]);
        }
        crate::test_support::trust_repo(local.path());
        let path = repo_path(&local);
        assert_eq!(
            GitWriter::auto_fetch(&path).unwrap(),
            AutoFetchOutcome::Fetched
        );
        assert!(!asked.exists(), "the timer's fetch started the dialog");
        GitWriter::fetch(&path, Some("origin")).unwrap();
        assert!(asked.exists(), "the fixture asks when a dialog is allowed");
    }

    /// Stopping the unattended fetch is not a failure to report.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_auto_fetch_is_skipped_not_failed() {
        let (local, _origin) = diverged_clone();
        let canceller = cancel_fetch_once_started(&local, stall_origin(&local));
        let outcome = GitWriter::auto_fetch(&repo_path(&local));
        assert_eq!(canceller.join().unwrap(), (0, 1));
        assert!(
            matches!(outcome, Ok(AutoFetchOutcome::Skipped { .. })),
            "{outcome:?}"
        );
    }

    /// Git's own settings can ask for tag pruning. No fetch the app runs may
    /// follow them unasked, the unattended one least of all.
    #[test]
    fn a_git_config_that_prunes_tags_deletes_none_on_an_ordinary_fetch() {
        let (local, _origin) = diverged_clone();
        let repo = local.path();
        for key in ["fetch.pruneTags", "remote.origin.pruneTags", "fetch.prune"] {
            git_text(repo, &["config", key, "true"]).unwrap();
        }
        git_text(repo, &["tag", "never-pushed"]).unwrap();
        let path = repo_path(&local);
        GitWriter::fetch(&path, Some("origin")).unwrap();
        GitWriter::fetch(&path, None).unwrap();
        assert_eq!(
            GitWriter::auto_fetch(&path).unwrap(),
            AutoFetchOutcome::Fetched
        );
        assert_eq!(
            git_text(repo, &["tag", "--list"]).unwrap().trim(),
            "never-pushed"
        );
    }

    #[test]
    fn fetch_options_validate_rejects_invalid_and_contradictory_flags() {
        assert!(FetchOptions::default().validate().is_ok());
        assert!(FetchOptions {
            deepen: Some(1),
            ..FetchOptions::default()
        }
        .validate()
        .is_ok());
        assert!(FetchOptions {
            deepen: Some(MAX_CLONE_DEPTH),
            ..FetchOptions::default()
        }
        .validate()
        .is_ok());
        assert!(FetchOptions {
            unshallow: true,
            ..FetchOptions::default()
        }
        .validate()
        .is_ok());

        assert!(FetchOptions {
            deepen: Some(0),
            ..FetchOptions::default()
        }
        .validate()
        .is_err());
        assert!(FetchOptions {
            deepen: Some(MAX_CLONE_DEPTH + 1),
            ..FetchOptions::default()
        }
        .validate()
        .is_err());
        assert!(FetchOptions {
            deepen: Some(5),
            unshallow: true,
            ..FetchOptions::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn fetch_argv_preserves_defaults_and_maps_all_five_options() {
        assert_eq!(
            GitWriter::fetch_argv(None, &FetchOptions::default()),
            ["git", "fetch", "--all", "--prune", "--no-prune-tags"]
        );
        assert_eq!(
            GitWriter::fetch_argv(Some("origin"), &FetchOptions::default()),
            ["git", "fetch", "--no-prune-tags", "origin"]
        );
        assert_eq!(
            GitWriter::fetch_argv(
                None,
                &FetchOptions {
                    prune: Some(false),
                    ..FetchOptions::default()
                },
            ),
            ["git", "fetch", "--all", "--no-prune-tags"]
        );
        // Git ignores --prune-tags unless --prune is also present.
        assert_eq!(
            GitWriter::fetch_argv(
                Some("origin"),
                &FetchOptions {
                    prune: Some(false),
                    prune_tags: true,
                    ..FetchOptions::default()
                },
            ),
            ["git", "fetch", "--prune", "--prune-tags", "origin"]
        );
        assert_eq!(
            GitWriter::fetch_argv(
                Some("origin"),
                &FetchOptions {
                    prune: Some(true),
                    tags: true,
                    prune_tags: true,
                    deepen: Some(10),
                    unshallow: false,
                    // A confirmation is the app's own check, never a Git flag.
                    confirmed_prune_tags: Some("agreed".into()),
                },
            ),
            [
                "git",
                "fetch",
                "--prune",
                "--tags",
                "--prune-tags",
                "--deepen",
                "10",
                "origin"
            ]
        );
        assert_eq!(
            GitWriter::fetch_argv(
                Some("origin"),
                &FetchOptions {
                    unshallow: true,
                    ..FetchOptions::default()
                },
            ),
            ["git", "fetch", "--no-prune-tags", "--unshallow", "origin"]
        );
    }

    #[test]
    fn fetch_options_serde_defaults_and_denies_unknown_fields() {
        let parsed: FetchOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, FetchOptions::default());

        let full: FetchOptions = serde_json::from_str(
            r#"{"prune":true,"tags":true,"prune_tags":true,"deepen":3,"unshallow":false}"#,
        )
        .unwrap();
        assert_eq!(
            full,
            FetchOptions {
                prune: Some(true),
                tags: true,
                prune_tags: true,
                deepen: Some(3),
                unshallow: false,
                confirmed_prune_tags: None,
            }
        );

        assert!(serde_json::from_str::<FetchOptions>(r#"{"unknown_flag":true}"#).is_err());
    }

    #[test]
    fn fetch_with_deepen_and_unshallow_expand_shallow_clone() {
        let src = init_repo_with_commit();
        write_commit(&src, "two.txt", "2\n", "two");
        write_commit(&src, "three.txt", "3\n", "three");
        write_commit(&src, "four.txt", "4\n", "four");
        let parent = tempfile::TempDir::new().unwrap();
        let url = format!("file://{}", src.path().display());
        let cloned = GitWriter::clone_repo_with(
            &url,
            parent.path().join("shallow").to_str().unwrap(),
            &CloneOptions {
                depth: Some(1),
                ..CloneOptions::default()
            },
            &mut |_| {},
        )
        .unwrap();
        let cloned_path = Path::new(&cloned);
        crate::test_support::trust_repo(cloned_path);

        assert_eq!(
            git_text(cloned_path, &["rev-list", "--count", "HEAD"])
                .unwrap()
                .trim(),
            "1"
        );

        // Invalid options fail before spawning Git.
        assert!(GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                deepen: Some(0),
                ..FetchOptions::default()
            },
        )
        .is_err());
        assert!(GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                deepen: Some(1),
                unshallow: true,
                ..FetchOptions::default()
            },
        )
        .is_err());

        // Depth options need a named remote: `--all` would drop them.
        for options in [
            FetchOptions {
                deepen: Some(1),
                ..FetchOptions::default()
            },
            FetchOptions {
                unshallow: true,
                ..FetchOptions::default()
            },
        ] {
            let error = GitWriter::fetch_with(&cloned, None, &options).unwrap_err();
            assert!(error.message().contains("Choose one remote"));
        }

        // Deepen by 1 commit: 1 -> 2 commits.
        GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                deepen: Some(1),
                ..FetchOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            git_text(cloned_path, &["rev-list", "--count", "HEAD"])
                .unwrap()
                .trim(),
            "2"
        );

        // Unshallow brings the remaining commits: 2 -> 4 commits.
        GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                unshallow: true,
                ..FetchOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            git_text(cloned_path, &["rev-list", "--count", "HEAD"])
                .unwrap()
                .trim(),
            "4"
        );
        assert!(
            !cloned_path.join(".git/shallow").exists(),
            "unshallow removes .git/shallow"
        );
    }

    #[test]
    fn fetch_with_tags_and_prune_tags_syncs_and_prunes_tags() {
        let src = init_repo_with_commit();
        git_in(src.path(), &["tag", "v1.0"]);
        let parent = tempfile::TempDir::new().unwrap();
        let url = format!("file://{}", src.path().display());
        let cloned = GitWriter::clone_repo_with(
            &url,
            parent.path().join("tags").to_str().unwrap(),
            &CloneOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        let cloned_path = Path::new(&cloned);
        crate::test_support::trust_repo(cloned_path);

        // Add an unreferenced-by-branch tag on a detached commit so --tags is needed.
        git_in(src.path(), &["checkout", "--detach"]);
        write_commit(&src, "detached.txt", "d\n", "detached");
        git_in(src.path(), &["tag", "v2.0-detached"]);
        git_in(src.path(), &["checkout", "main"]);

        GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                tags: true,
                ..FetchOptions::default()
            },
        )
        .unwrap();
        let tags_after_fetch = git_text(cloned_path, &["tag", "-l"]).unwrap();
        assert!(
            tags_after_fetch.lines().any(|t| t == "v2.0-detached"),
            "expected v2.0-detached in {tags_after_fetch:?}"
        );

        // Delete v1.0 on the remote and fetch with prune_tags (even with prune: Some(false)).
        git_in(src.path(), &["tag", "-d", "v1.0"]);
        let preview = crate::engine::remotes::prune_tags_preview(&cloned, "origin").unwrap();
        assert_eq!(preview.tags, ["v1.0"]);
        GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                prune: Some(false),
                prune_tags: true,
                confirmed_prune_tags: Some(preview.token),
                ..FetchOptions::default()
            },
        )
        .unwrap();
        let tags_after_prune = git_text(cloned_path, &["tag", "-l"]).unwrap();
        assert!(
            !tags_after_prune.lines().any(|t| t == "v1.0"),
            "v1.0 should have been pruned: {tags_after_prune:?}"
        );
    }

    /// A clone of a repository tagged `shared`, holding `never-pushed` as well.
    fn clone_with_a_tag_only_it_has() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let src = init_repo_with_commit();
        git_in(src.path(), &["tag", "shared"]);
        let parent = tempfile::TempDir::new().unwrap();
        let cloned = GitWriter::clone_repo_with(
            &format!("file://{}", src.path().display()),
            parent.path().join("clone").to_str().unwrap(),
            &CloneOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        crate::test_support::trust_repo(Path::new(&cloned));
        git_in(Path::new(&cloned), &["tag", "never-pushed"]);
        (src, parent, cloned)
    }

    fn tag_names(repo: &str) -> Vec<String> {
        git_text(Path::new(repo), &["tag", "-l"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn prune_tags_only() -> FetchOptions {
        FetchOptions {
            prune_tags: true,
            ..FetchOptions::default()
        }
    }

    /// One checkbox deleted every local tag the remote did not have, the ones
    /// never pushed anywhere included, and a deleted tag leaves no reflog.
    #[test]
    fn a_tag_pruning_fetch_nobody_confirmed_deletes_no_tag() {
        let (_src, _parent, cloned) = clone_with_a_tag_only_it_has();
        let answer = GitWriter::fetch_with(&cloned, Some("origin"), &prune_tags_only());
        assert_eq!(tag_names(&cloned), ["never-pushed", "shared"]);
        let refusal = answer.expect_err("the fetch must be refused, not half done");
        assert!(
            refusal
                .message()
                .contains("1 local tag that 'origin' does not have"),
            "{}",
            refusal.message()
        );
    }

    /// Each remote would delete the tags only another one has.
    #[test]
    fn pruning_tags_is_refused_for_all_remotes() {
        let (_src, _parent, cloned) = clone_with_a_tag_only_it_has();
        let answer = GitWriter::fetch_with(&cloned, None, &prune_tags_only());
        assert_eq!(tag_names(&cloned), ["never-pushed", "shared"]);
        let refusal = answer.expect_err("no remote was named");
        assert!(refusal.message().contains("Choose one remote"));
    }

    #[test]
    fn a_confirmed_tag_pruning_fetch_deletes_exactly_the_previewed_tags() {
        let (_src, _parent, cloned) = clone_with_a_tag_only_it_has();
        let preview = crate::engine::remotes::prune_tags_preview(&cloned, "origin").unwrap();
        assert_eq!(preview.total, 1);
        assert_eq!(preview.tags, ["never-pushed"]);

        // A tag made after the person looked is not one they agreed to lose.
        git_in(Path::new(&cloned), &["tag", "made-later"]);
        let confirmed = |token: &str| FetchOptions {
            confirmed_prune_tags: Some(token.to_string()),
            ..prune_tags_only()
        };
        let refusal =
            GitWriter::fetch_with(&cloned, Some("origin"), &confirmed(&preview.token)).unwrap_err();
        assert!(refusal.message().contains("changed since you confirmed"));
        assert_eq!(tag_names(&cloned), ["made-later", "never-pushed", "shared"]);

        let again = crate::engine::remotes::prune_tags_preview(&cloned, "origin").unwrap();
        GitWriter::fetch_with(&cloned, Some("origin"), &confirmed(&again.token)).unwrap();
        assert_eq!(tag_names(&cloned), ["shared"]);

        // Nothing left to delete, so nothing to confirm.
        GitWriter::fetch_with(&cloned, Some("origin"), &prune_tags_only()).unwrap();
        assert_eq!(tag_names(&cloned), ["shared"]);
    }

    /// An unreachable remote is an error. An empty list would read as "nothing
    /// will be deleted".
    #[test]
    fn a_tag_comparison_that_could_not_run_is_an_error() {
        let (src, _parent, cloned) = clone_with_a_tag_only_it_has();
        drop(src);
        assert!(crate::engine::remotes::prune_tags_preview(&cloned, "origin").is_err());
        assert!(crate::engine::remotes::prune_tags_preview(&cloned, "nowhere").is_err());
        assert!(GitWriter::fetch_with(&cloned, Some("origin"), &prune_tags_only()).is_err());
        assert_eq!(tag_names(&cloned), ["never-pushed", "shared"]);
    }

    #[test]
    fn fetch_with_single_remote_prune_removes_stale_tracking_branch() {
        let src = init_repo_with_commit();
        git_in(src.path(), &["branch", "ephemeral"]);
        let parent = tempfile::TempDir::new().unwrap();
        let url = format!("file://{}", src.path().display());
        let cloned = GitWriter::clone_repo_with(
            &url,
            parent.path().join("prune").to_str().unwrap(),
            &CloneOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        let cloned_path = Path::new(&cloned);
        crate::test_support::trust_repo(cloned_path);

        git_in(src.path(), &["branch", "-D", "ephemeral"]);

        // Default single-remote fetch does not prune.
        GitWriter::fetch(&cloned, Some("origin")).unwrap();
        let refs_default = git_text(cloned_path, &["branch", "-r"]).unwrap();
        assert!(
            refs_default.contains("origin/ephemeral"),
            "default single-remote fetch must not prune: {refs_default:?}"
        );

        // Explicit prune: Some(true) removes the stale tracking ref.
        GitWriter::fetch_with(
            &cloned,
            Some("origin"),
            &FetchOptions {
                prune: Some(true),
                ..FetchOptions::default()
            },
        )
        .unwrap();
        let refs_pruned = git_text(cloned_path, &["branch", "-r"]).unwrap();
        assert!(
            !refs_pruned.contains("origin/ephemeral"),
            "prune: Some(true) should remove stale tracking ref: {refs_pruned:?}"
        );
    }

    /// The bug as reported: a pre-commit hook slower than the 90 s read
    /// timeout. Real time, so ignored by default; run it with
    /// `cargo test --lib slow_pre_commit_hook_past_ninety_seconds -- --ignored`.
    #[cfg(unix)]
    #[test]
    #[ignore = "sleeps 95 s in a real pre-commit hook"]
    fn slow_pre_commit_hook_past_ninety_seconds_still_commits() {
        let dir = init_repo_with_commit();
        install_hook(dir.path(), "pre-commit", "sleep 95");
        std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
        git_in(dir.path(), &["add", "tracked.txt"]);
        GitWriter::commit(&repo_path(&dir), "slow hook", false)
            .expect("a slow hook is not a hung git");
        assert_eq!(head_message(&dir).trim(), "slow hook");
    }

    /// A selection of 300 paths used to be three `git add` processes (one per
    /// 128 paths) that could stop partway. It is one, and stages everything.
    #[test]
    fn staging_and_unstaging_a_selection_is_one_process_each() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = (0..300).map(|i| format!("dir/f {i}.txt")).collect();
        std::fs::create_dir_all(dir.path().join("dir")).unwrap();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        let staged = |dir: &tempfile::TempDir| {
            let out = std::process::Command::new("git")
                .args(["diff", "--cached", "--name-only", "-z"])
                .current_dir(dir.path())
                .output_locked()
                .expect("git diff --cached");
            String::from_utf8_lossy(&out.stdout)
                .split('\0')
                .filter(|p| !p.is_empty())
                .count()
        };

        let (staged_result, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::change_index_with(&path, &files, IndexAction::Stage, |_| Ok(()))
        });
        assert_eq!(staged_result.expect("stage").1, 300);
        assert_eq!(
            labels.iter().filter(|l| l.as_str() == "git add").count(),
            1,
            "{labels:?}"
        );
        assert_eq!(staged(&dir), 300);

        let (unstaged_result, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::change_index_with(&path, &files, IndexAction::Unstage, |_| Ok(()))
        });
        assert_eq!(unstaged_result.expect("unstage").1, 300);
        assert_eq!(
            labels.iter().filter(|l| l.as_str() == "git reset").count(),
            1,
            "{labels:?}"
        );
        assert_eq!(staged(&dir), 0);
    }

    fn staged_names(dir: &tempfile::TempDir) -> std::collections::BTreeSet<String> {
        let out = std::process::Command::new("git")
            .args(["diff", "--cached", "--name-only", "-z"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git diff --cached");
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect()
    }

    fn adds(labels: &[String]) -> usize {
        labels.iter().filter(|l| l.as_str() == "git add").count()
    }

    /// The hub-rename cost: the number of `git add` processes depends on the
    /// batch size, never on how many files there are beyond it.
    #[test]
    fn staging_many_files_attributed_costs_one_process_per_batch() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::create_dir_all(dir.path().join("n")).unwrap();
        for (count, expected) in [(0, 0), (1, 1), (10, 1), (2 * STAGE_BATCH_PATHS + 1, 3)] {
            let files: Vec<String> = (0..count).map(|i| format!("n/{count}-{i}.md")).collect();
            for file in &files {
                std::fs::write(dir.path().join(file), "x\n").unwrap();
            }
            let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
                GitWriter::stage_files_attributed(&path, &files)
            });
            assert_eq!(outcomes.len(), count);
            assert!(outcomes.iter().all(Result::is_ok), "{count}: {outcomes:?}");
            assert_eq!(adds(&labels), expected, "{count} files: {labels:?}");
        }
        assert_eq!(staged_names(&dir).len(), 1 + 10 + 2 * STAGE_BATCH_PATHS + 1);
    }

    /// One vanished file fails the whole `git add`; it must be named, and the
    /// files beside it must still be staged.
    #[test]
    fn a_failed_batch_reports_each_files_own_outcome() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = (0..40).map(|i| format!("f{i}.md")).collect();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        for gone in [3usize, 17, 39] {
            std::fs::remove_file(dir.path().join(&files[gone])).unwrap();
        }
        let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::stage_files_attributed(&path, &files)
        });
        for (index, outcome) in outcomes.iter().enumerate() {
            assert_eq!(
                outcome.is_err(),
                [3, 17, 39].contains(&index),
                "{index}: {outcome:?}"
            );
        }
        let expected: std::collections::BTreeSet<String> = files
            .iter()
            .enumerate()
            .filter(|(i, _)| ![3, 17, 39].contains(i))
            .map(|(_, f)| f.clone())
            .collect();
        assert_eq!(staged_names(&dir), expected);
        assert!(
            adds(&labels) < files.len(),
            "attribution is not per-file spawns: {labels:?}"
        );
    }

    /// Many bad files cost a constant number of processes, and the files the
    /// halving never reached say so rather than being reported staged.
    #[test]
    fn halving_a_failed_batch_is_bounded() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = (0..400).map(|i| format!("never-written-{i}.md")).collect();
        let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::stage_files_attributed(&path, &files)
        });
        assert!(outcomes.iter().all(Result::is_err));
        assert!(
            adds(&labels) <= 1 + 2 * STAGE_SPLIT_BUDGET,
            "{}",
            adds(&labels)
        );
        assert!(
            outcomes
                .iter()
                .any(|o| o.as_ref().unwrap_err().contains("not attributed")),
            "an unattributed batch is labelled as one"
        );
        assert!(staged_names(&dir).is_empty());
    }

    /// Names git or the shell would read as something else stage as themselves.
    #[test]
    fn staging_attributed_treats_exotic_names_literally() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        // Windows cannot hold the names with `:`, `*`, `?`, a newline or a tab.
        let names: Vec<&str> = [
            "-leading-dash.md",
            ":(top)magic.md",
            ":(glob)**.md",
            "star*.md",
            "two  spaces and 'quote'.md",
            "line\nbreak.md",
            "tab\there.md",
            "caf\u{e9}-nfc.md",
            "cafe\u{301}-decomposed.md",
            "#hash?query%41.md",
        ]
        .into_iter()
        .filter(|name| crate::test_support::platform_can_hold(name))
        .collect();
        let files: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        for name in &names {
            std::fs::write(dir.path().join(name), "x\n").unwrap();
        }
        // A file that exists but must not be swept in by `*` or `**`.
        std::fs::write(dir.path().join("bystander.md"), "x\n").unwrap();
        let outcomes = GitWriter::stage_files_attributed(&path, &files);
        assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
        let staged = staged_names(&dir);
        assert!(!staged.contains("bystander.md"), "{staged:?}");
        for name in &names {
            // git on macOS may record a decomposed name precomposed.
            let precomposed = name.replace("e\u{301}", "\u{e9}");
            assert!(
                staged.iter().any(|s| s == name || *s == precomposed),
                "{name:?} not in {staged:?}"
            );
        }
    }

    /// `git add --pathspec-from-file` exits 0 and stages nothing for a
    /// decomposed spelling on macOS. Such names must still be staged, in a
    /// bounded number of processes, never reported staged while absent.
    #[test]
    fn decomposed_names_are_staged_not_silently_skipped() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = (0..300).map(|i| format!("cafe\u{301}-{i}.md")).collect();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::stage_files_attributed(&path, &files)
        });
        assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
        assert_eq!(staged_names(&dir).len(), files.len());
        assert!(
            adds(&labels) <= 300usize.div_ceil(MAX_INDEX_CHUNK_PATHS),
            "{labels:?}"
        );
    }

    /// A lock someone else holds is not one file's fault: it is reported for
    /// the group after the bounded retry, not halved into more waiting.
    #[test]
    fn a_held_index_lock_is_reported_for_the_group_without_halving() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = (0..8).map(|i| format!("l{i}.md")).collect();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        let lock = dir.path().join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::stage_files_attributed(&path, &files)
        });
        std::fs::remove_file(&lock).unwrap();
        assert!(outcomes.iter().all(Result::is_err), "{outcomes:?}");
        assert!(staged_names(&dir).is_empty());
        // The retry loop re-spawns the same one batch; halving would show as
        // a second, smaller group's worth of spawns.
        assert!(adds(&labels) <= 4, "{labels:?}");
    }

    /// The invariant under every attribution: a file reported staged is in the
    /// index, and a file reported failed is not (git's own list is the judge).
    fn assert_outcomes_match_index(
        dir: &tempfile::TempDir,
        files: &[String],
        outcomes: &[Result<(), CommandError>],
    ) {
        let staged = staged_names(dir);
        for (file, outcome) in files.iter().zip(outcomes) {
            let precomposed = file.replace("e\u{301}", "\u{e9}");
            let in_index = staged.contains(file) || staged.contains(&precomposed);
            assert_eq!(
                outcome.is_ok(),
                in_index,
                "{file:?}: reported {outcome:?}, index has it: {in_index}"
            );
        }
    }

    /// `git add` exits 1 for an ignored path yet stages the rest of its
    /// pathspec set, so a failed batch is not always an untouched index.
    #[test]
    fn an_ignored_file_in_a_batch_is_named_and_the_rest_staged() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::write(dir.path().join(".gitignore"), "skip-*\n").unwrap();
        let files: Vec<String> = ["a.md", "skip-me.md", "b.md", "skip-too.md", "c.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        let outcomes = GitWriter::stage_files_attributed(&path, &files);
        assert_outcomes_match_index(&dir, &files, &outcomes);
        assert!(outcomes[1].is_err() && outcomes[3].is_err());
        assert!(outcomes[0].is_ok() && outcomes[2].is_ok() && outcomes[4].is_ok());
    }

    /// Past the halving budget no file may read as failed while git staged it,
    /// nor staged while it is absent from the index.
    #[test]
    fn an_exhausted_halving_budget_never_misreports_a_staged_file() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::write(dir.path().join(".gitignore"), "skip-*\n").unwrap();
        let files: Vec<String> = (0..600)
            .map(|i| {
                if i % 7 == 3 {
                    format!("skip-{i}.md")
                } else {
                    format!("ok-{i}.md")
                }
            })
            .collect();
        for file in &files {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        let outcomes = GitWriter::stage_files_attributed(&path, &files);
        assert_outcomes_match_index(&dir, &files, &outcomes);
    }

    /// A directory, a symlink and a dangling symlink are paths git can stage;
    /// each is reported as the index shows it.
    #[cfg(unix)]
    #[test]
    fn directories_and_symlinks_are_reported_as_the_index_shows_them() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::create_dir_all(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("d/in.md"), "x\n").unwrap();
        std::fs::write(dir.path().join("t.md"), "x\n").unwrap();
        std::os::unix::fs::symlink("t.md", dir.path().join("link.md")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", dir.path().join("dangling.md")).unwrap();
        let files: Vec<String> = ["t.md", "link.md", "dangling.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let outcomes = GitWriter::stage_files_attributed(&path, &files);
        assert_outcomes_match_index(&dir, &files, &outcomes);
        assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
        let dirs = vec!["d".to_string()];
        let outcomes = GitWriter::stage_files_attributed(&path, &dirs);
        assert!(outcomes[0].is_ok());
        assert!(staged_names(&dir).contains("d/in.md"));
    }

    /// A set mixing ASCII and non-ASCII names with vanished files of each kind:
    /// the two transports run in sequence, so a failure in the second leaves
    /// the first applied, and the per-file outcomes must still be exact.
    #[test]
    fn a_mixed_batch_with_vanished_files_of_both_kinds_is_attributed_exactly() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let files: Vec<String> = [
            "a1.md",
            "cafe\u{301}-1.md",
            "gone-ascii.md",
            "a2.md",
            "cafe\u{301}-gone.md",
            "cafe\u{301}-2.md",
            "a3.md",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        for file in &files {
            if !file.contains("gone") {
                std::fs::write(dir.path().join(file), "x\n").unwrap();
            }
        }
        let outcomes = GitWriter::stage_files_attributed(&path, &files);
        assert_outcomes_match_index(&dir, &files, &outcomes);
        assert!(outcomes[2].is_err() && outcomes[4].is_err(), "{outcomes:?}");
        assert_eq!(outcomes.iter().filter(|o| o.is_ok()).count(), 5);
    }

    /// A policy refusal from `judge` must fail closed before running `git add`
    /// and must never halve the batch to stage allowed siblings.
    #[test]
    fn stage_files_attributed_with_fails_closed_on_gate_denial_without_halving() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::write(dir.path().join("allowed.txt"), "ok\n").unwrap();
        std::fs::write(dir.path().join("restricted.txt"), "secret\n").unwrap();
        let files = vec!["allowed.txt".to_string(), "restricted.txt".to_string()];

        let mut seen_argvs: Vec<Vec<String>> = Vec::new();
        let (outcomes, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::stage_files_attributed_with(&path, &files, |argv| {
                seen_argvs.push(argv.iter().map(|s| (*s).to_string()).collect());
                if argv.iter().any(|arg| arg.contains("restricted.txt")) {
                    return Err(CommandError::from("policy denied: restricted.txt"));
                }
                Ok(())
            })
        });

        assert_eq!(
            seen_argvs.len(),
            1,
            "gate denial must not halve/retry sub-batches: {seen_argvs:?}"
        );
        assert_eq!(
            seen_argvs[0],
            vec![
                "git",
                "add",
                "--",
                ":(literal)allowed.txt",
                ":(literal)restricted.txt"
            ]
        );
        assert_eq!(
            adds(&labels),
            0,
            "no git add process may spawn after gate denial: {labels:?}"
        );
        assert!(
            outcomes.iter().all(|o| {
                o.as_ref()
                    .is_err_and(|e| e.message().contains("policy denied: restricted.txt"))
            }),
            "every slot must carry the gate denial: {outcomes:?}"
        );
        assert!(
            staged_names(&dir).is_empty(),
            "neither allowed nor restricted file may be staged: {:?}",
            staged_names(&dir)
        );
    }

    /// An error from a mixed selection says what was applied: the plain paths
    /// went in before the accented ones failed.
    #[test]
    fn a_failed_mixed_selection_does_not_claim_nothing_was_applied() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        std::fs::write(dir.path().join("plain.md"), "x\n").unwrap();
        let files = vec!["plain.md".to_string(), "cafe\u{301}-gone.md".to_string()];
        let result = GitWriter::change_index_with(&path, &files, IndexAction::Stage, |_| Ok(()));
        let error = result.expect_err("one path is missing");
        let staged = staged_names(&dir);
        assert!(
            !staged.contains("plain.md") || error.contains("partly"),
            "plain.md is staged but the error reads as all-or-nothing: {error}",
            error = error.message()
        );
    }

    #[test]
    fn unstaging_a_decomposed_name_unstages_it() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let name = "cafe\u{301}-unstage.md".to_string();
        std::fs::write(dir.path().join(&name), "x\n").unwrap();
        GitWriter::stage_file(&path, &name).unwrap();
        assert_eq!(staged_names(&dir).len(), 1);
        GitWriter::unstage_file(&path, &name).unwrap();
        assert!(staged_names(&dir).is_empty(), "{:?}", staged_names(&dir));
    }

    /// Every argv a chunk becomes stays far from the OS command-length limit,
    /// whatever the path lengths, and keeps to the path-count bound.
    #[test]
    fn index_chunks_bound_both_the_argv_bytes_and_the_path_count() {
        let prefix: Vec<String> = ["git", "add", "--"].iter().map(|s| s.to_string()).collect();
        for len in [1usize, 40, 1000, 4000] {
            let paths: Vec<String> = (0..500)
                .map(|i| format!(":(literal){}{i}", "\u{e9}".repeat(len / 2)))
                .collect();
            let chunks = index_chunks(&prefix, &paths);
            assert_eq!(
                chunks.iter().map(|c| c.len() - prefix.len()).sum::<usize>(),
                paths.len()
            );
            for chunk in &chunks {
                let bytes: usize = chunk.iter().map(|a| a.len() + 1).sum();
                assert!(chunk.len() - prefix.len() <= MAX_INDEX_CHUNK_PATHS);
                // One path can exceed the byte budget alone (it is at most
                // 4096 bytes); several never do.
                assert!(
                    bytes <= MAX_INDEX_ARGV_BYTES || chunk.len() - prefix.len() == 1,
                    "{len}: {bytes}"
                );
            }
        }
    }

    #[test]
    fn intent_to_add_enables_selective_hunk_staging_on_untracked_file() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let file = "notes.txt";
        std::fs::write(dir.path().join(file), "alpha\nbeta\ngamma\n").unwrap();

        let mut judged = Vec::new();
        let (verdicts, completed) = GitWriter::change_index_with(
            &path,
            &[file.to_string()],
            IndexAction::IntentToAdd,
            |argv| {
                judged.push(argv.iter().map(|s| s.to_string()).collect::<Vec<_>>());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(verdicts.len(), 1);
        assert_eq!(completed, 1);
        assert_eq!(
            judged,
            vec![vec![
                "git".to_string(),
                "add".to_string(),
                "-N".to_string(),
                "--".to_string(),
                format!(":(literal){file}"),
            ]]
        );

        let diff = git_text(dir.path(), &["diff", "--", file]).unwrap();
        assert!(
            diff.contains("--- /dev/null"),
            "expected --- /dev/null in intent-to-add diff, got:\n{diff}"
        );

        // The patch the page's selection builds: two of the three added lines.
        let added = |number: u32, content: &str, is_selected: bool| crate::diff::UnifiedDiffLine {
            line_type: crate::diff::DiffLineType::Addition,
            old_line_no: None,
            new_line_no: Some(number),
            content: content.to_string(),
            is_selected,
            no_newline: false,
        };
        let shown_diff = crate::diff::FilePatch {
            old_path: "/dev/null".to_string(),
            new_path: file.to_string(),
            hunks: vec![crate::diff::UnifiedDiffHunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 3,
                header: String::new(),
                lines: vec![
                    added(1, "alpha", true),
                    added(2, "beta", true),
                    added(3, "gamma", false),
                ],
            }],
        };
        let selective_patch = crate::diff::PatchBuilder::build_selective_patch(&shown_diff, true);
        // `git diff` shows a file marked this way as new: an all-zero old id.
        let shown = IndexEntry::shown_by(&shown_diff, true, "0000000");
        GitWriter::apply_patch_to_index(&path, &selective_patch, &shown).unwrap();

        let staged = git_text(dir.path(), &["diff", "--cached", "--", file]).unwrap();
        assert!(staged.contains("+alpha\n+beta\n"), "staged diff:\n{staged}");
        assert!(
            !staged.contains("+gamma"),
            "gamma must remain unstaged:\n{staged}"
        );

        let unstaged = git_text(dir.path(), &["diff", "--", file]).unwrap();
        assert!(
            unstaged.contains("+gamma"),
            "gamma must remain unstaged:\n{unstaged}"
        );
    }

    #[test]
    fn set_executable_mode_flips_index_mode_and_honors_gate_denials() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let file = "run.sh";
        std::fs::write(dir.path().join(file), "#!/bin/sh\necho hi\n").unwrap();
        git_in(dir.path(), &["add", "--", file]);
        git_in(dir.path(), &["commit", "-q", "-m", "add script"]);

        let mode_of = |name: &str| -> String {
            let out = git_text(dir.path(), &["ls-files", "--stage", "--", name]).unwrap();
            out.split_whitespace().next().unwrap_or("").to_string()
        };
        assert_eq!(mode_of(file), "100644");
        let blob = git_text(dir.path(), &["rev-parse", ":run.sh"])
            .unwrap()
            .trim()
            .to_string();
        // An edit nobody staged: changing the mode must not stage it.
        std::fs::write(dir.path().join(file), "#!/bin/sh\necho changed\n").unwrap();

        // Gate denial must prevent any index write.
        let denied = GitWriter::set_executable_mode_with(&path, &[file.to_string()], true, |_| {
            Err::<(), CommandError>("denied by policy".into())
        });
        assert!(denied.is_err());
        assert_eq!(mode_of(file), "100644");

        // Flip to executable (+x -> 100755).
        let mut judged = Vec::new();
        let (verdicts, completed) =
            GitWriter::set_executable_mode_with(&path, &[file.to_string()], true, |argv| {
                judged.push(argv.iter().map(|s| s.to_string()).collect::<Vec<_>>());
                Ok(())
            })
            .unwrap();
        assert_eq!(verdicts.len(), 1);
        assert_eq!(completed, 1);
        assert_eq!(
            judged,
            vec![vec![
                "git".to_string(),
                "update-index".to_string(),
                "--cacheinfo".to_string(),
                format!("100755,{blob},{file}"),
            ]]
        );
        assert_eq!(mode_of(file), "100755");
        assert_eq!(
            git_text(dir.path(), &["rev-parse", ":run.sh"])
                .unwrap()
                .trim(),
            blob
        );

        // Flip back to non-executable (-x -> 100644).
        let mut judged_off = Vec::new();
        let (_, completed_off) =
            GitWriter::set_executable_mode_with(&path, &[file.to_string()], false, |argv| {
                judged_off.push(argv.iter().map(|s| s.to_string()).collect::<Vec<_>>());
                Ok(())
            })
            .unwrap();
        assert_eq!(completed_off, 1);
        assert_eq!(
            judged_off,
            vec![vec![
                "git".to_string(),
                "update-index".to_string(),
                "--cacheinfo".to_string(),
                format!("100644,{blob},{file}"),
            ]]
        );
        assert_eq!(mode_of(file), "100644");
    }

    #[test]
    fn set_executable_mode_rejects_untracked_paths_with_clear_error() {
        let dir = init_repo_with_commit();
        let path = repo_path(&dir);
        let file = "untracked.sh";
        std::fs::write(dir.path().join(file), "#!/bin/sh\n").unwrap();

        let err = GitWriter::set_executable_mode_with(&path, &[file.to_string()], true, |_| Ok(()))
            .unwrap_err();
        let msg = err.message();
        assert!(
            msg.contains("Executable mode update failed") && msg.contains("tracked in Git"),
            "unexpected error: {msg}"
        );
    }
}

/// Destructive actions are bound to a read that happened: a git read that
/// produced no answer is never taken as "not the default branch" or "HEAD is
/// detached".
#[cfg(all(test, unix))]
mod bound_to_checked_state {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::test_support::git_in;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn rev(dir: &Path, rev: &str) -> String {
        git_text(dir, &["rev-parse", rev])
            .unwrap()
            .trim()
            .to_string()
    }

    fn commit_file(dir: &Path, name: &str) -> String {
        std::fs::write(dir.join(name), name).unwrap();
        git_in(dir, &["add", "--", name]);
        git_in(dir, &["commit", "-q", "-m", name]);
        rev(dir, "HEAD")
    }

    fn repo_on(branch: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", branch]);
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        dir
    }

    fn branch_exists(dir: &Path, name: &str) -> bool {
        git_text(
            dir,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ],
        )
        .is_ok()
    }

    /// The default branch is `trunk2`, named only by origin/HEAD. When that
    /// read fails, a force delete must refuse rather than assume "not default".
    #[test]
    fn a_force_delete_refuses_when_the_default_branch_read_fails() {
        if !crate::test_support::mode_000_denies(
            "a_force_delete_refuses_when_the_default_branch_read_fails",
        ) {
            return;
        }
        let dir = repo_on("trunk2");
        let p = dir.path();
        git_in(p, &["remote", "add", "origin", "/nonexistent/origin.git"]);
        git_in(p, &["update-ref", "refs/remotes/origin/trunk2", "HEAD"]);
        git_in(
            p,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk2",
            ],
        );
        git_in(p, &["checkout", "-q", "-b", "feature"]);

        let head = p.join(".git/refs/remotes/origin/HEAD");
        std::fs::set_permissions(&head, std::fs::Permissions::from_mode(0o000)).unwrap();
        let read_fails =
            git_text(p, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]).is_err();
        let result = GitWriter::delete_branch(p.to_str().unwrap(), "trunk2", true);
        std::fs::set_permissions(&head, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert!(read_fails, "precondition: the remote-HEAD read must fail");
        assert!(
            result.is_err() && branch_exists(p, "trunk2"),
            "force-deleted the default branch after a failed remote-HEAD read: {result:?}"
        );
    }

    /// What landed is one commit, not the branch: work added to the branch since then is
    /// on nothing else, and clearing up after the landing must leave it.
    #[test]
    fn a_landed_branch_with_newer_work_is_not_deleted() {
        let dir = repo_on("main");
        let p = dir.path();
        let repo = p.to_str().unwrap();
        let oid = |rev: &str| git_text(p, &["rev-parse", rev]).unwrap().trim().to_string();
        git_in(p, &["checkout", "-q", "-b", "lane"]);
        git_in(p, &["commit", "-q", "--allow-empty", "-m", "landed"]);
        let landed = oid("lane");
        git_in(p, &["commit", "-q", "--allow-empty", "-m", "newer work"]);
        let newer = oid("lane");
        git_in(p, &["checkout", "-q", "main"]);

        for force in [false, true] {
            let refused = GitWriter::delete_landed_branch(repo, "lane", force, &landed)
                .expect_err("newer work went with the branch");
            assert!(refused.message().contains("has moved"), "{refused:?}");
            assert_eq!(oid("lane"), newer);
        }

        // Unchanged since the landing, it goes, and there is nothing to report.
        let done = GitWriter::delete_landed_branch(repo, "lane", true, &newer).unwrap();
        assert_eq!(done, None);
        assert!(!branch_exists(p, "lane"));

        // A commit made between the check and the deletion is kept and named.
        assert_eq!(
            keep_commit_made_since_landing(p, "lane", &landed, &landed),
            None
        );
        let said = keep_commit_made_since_landing(p, "lane", &landed, &newer).unwrap();
        assert!(said.contains(&format!("git branch lane {newer}")), "{said}");
        let kept = git_text(
            p,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/gitpulse/backups/",
            ],
        )
        .unwrap();
        assert_eq!(kept.trim(), newer);

        // The command is for a shell.
        let said = keep_commit_made_since_landing(p, "x;y", &landed, &newer).unwrap();
        let command = format!("run: git branch 'x;y' {newer}");
        assert!(said.ends_with(&command), "{said}");
    }

    /// A refused `symbolic-ref HEAD` read is not "HEAD is detached": the
    /// rebase would miss that it moves the branch too.
    #[test]
    fn a_rebase_does_not_treat_a_failed_head_read_as_detached() {
        let dir = repo_on("main");
        let p = dir.path();
        let c1 = commit_file(p, "a.txt");
        let c2 = commit_file(p, "b.txt");
        let c3 = commit_file(p, "c.txt");

        // The plan covers all of c1..HEAD, so the refusal comes from the
        // failed HEAD read and not from the plan check.
        let result = crate::engine::process::with_forced_spawn_failure_of("symbolic-ref", || {
            GitWriter::execute_rebase_sequence(
                p.to_str().unwrap(),
                &c1,
                &[
                    RebaseStep {
                        commit_id: c2.clone(),
                        action: RebaseActionKind::Pick,
                    },
                    RebaseStep {
                        commit_id: c3.clone(),
                        action: RebaseActionKind::Pick,
                    },
                ],
            )
        });

        let on_branch = git_text(p, &["symbolic-ref", "--quiet", "HEAD"]).is_ok();
        assert!(
            result.is_err(),
            "a failed HEAD read let the rebase report {result:?}"
        );
        assert!(on_branch, "HEAD was left detached");
        assert_eq!(rev(p, "refs/heads/main"), c3, "main must not have moved");
    }

    /// The identity shown (and checked) is the one a commit records: git
    /// prefers `GIT_AUTHOR_*` to `user.*`, so the environment wins here too.
    #[test]
    fn the_environment_outranks_config_for_the_identity_as_it_does_in_git() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Config Name"]);
        git_in(p, &["config", "user.email", "config@example.test"]);
        let env = |name: &str| match name {
            "GIT_AUTHOR_NAME" | "GIT_COMMITTER_NAME" => Some("Env Name".to_string()),
            "GIT_AUTHOR_EMAIL" | "GIT_COMMITTER_EMAIL" => Some("env@example.test".to_string()),
            _ => None,
        };
        let ours = GitWriter::identity_with(p, &env).unwrap();

        let git_var = std::process::Command::new("git")
            .args(["var", "GIT_AUTHOR_IDENT"])
            .current_dir(p)
            .env("GIT_AUTHOR_NAME", "Env Name")
            .env("GIT_AUTHOR_EMAIL", "env@example.test")
            .env("GIT_COMMITTER_NAME", "Env Name")
            .env("GIT_COMMITTER_EMAIL", "env@example.test")
            .output_locked()
            .unwrap();
        let ident = String::from_utf8_lossy(&git_var.stdout).to_string();
        assert!(
            ident.starts_with(&format!(
                "{} <{}>",
                ours.name.as_deref().unwrap(),
                ours.email.as_deref().unwrap()
            )),
            "identity {ours:?} is not what git records: {ident}"
        );
        assert_eq!(ours.name.as_deref(), Some("Env Name"));
        assert_eq!(ours.email.as_deref(), Some("env@example.test"));
    }

    #[test]
    fn op_log_undo_restores_refs_atomically_via_cas_refuses_moved_ref_and_logs_before_after_refs() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);

        std::fs::write(p.join("f.txt"), "base\n").unwrap();
        git_in(p, &["add", "--", "f.txt"]);
        git_in(p, &["commit", "-q", "-m", "base"]);
        let main_before = rev(p, "refs/heads/main");

        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(p.join("feature.txt"), "feat-1\n").unwrap();
        git_in(p, &["add", "--", "feature.txt"]);
        git_in(p, &["commit", "-q", "-m", "feat-1"]);
        let feature_before = rev(p, "refs/heads/feature");
        git_in(p, &["tag", "v0.1.0", "refs/heads/main"]);

        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();

        let snap = GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git rebase main",
            Some("sess-1"),
            None,
            1_700_000_010_000,
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("snapshot must succeed");
        assert_eq!(snap.seq, 1);
        assert_eq!(snap.op_ref, "refs/gitpulse/ops/1");
        assert_eq!(snap.refs.len(), 3);

        // Simulate an agent git write moving both feature and tag after snapshot.
        std::fs::write(p.join("feature.txt"), "feat-rewritten\n").unwrap();
        git_in(p, &["add", "--", "feature.txt"]);
        git_in(p, &["commit", "-q", "--amend", "-m", "feat-rewritten"]);
        let feature_after_agent = rev(p, "refs/heads/feature");
        assert_ne!(feature_after_agent, feature_before);
        git_in(p, &["tag", "-f", "v0.1.0", "refs/heads/feature"]);

        // Review undo while clean -> move a ref externally before confirming -> must refuse & name moved ref!
        let stale_plan = GitWriter::prepare_op_undo(repo_str, 1).expect("prepare_op_undo");
        std::fs::write(p.join("extra.txt"), "extra\n").unwrap();
        git_in(p, &["add", "--", "extra.txt"]);
        git_in(p, &["commit", "-q", "-m", "extra move after review"]);
        let feature_externally_moved = rev(p, "refs/heads/feature");
        let moved_err =
            GitWriter::undo_op_snapshot_with_gate(repo_str, &stale_plan, &mut |_| Ok(()))
                .expect_err("moved ref after review must be refused by CAS");
        assert!(
            moved_err.message().contains("refs/heads/feature"),
            "refusal must name moved ref: {}",
            moved_err.message()
        );
        // Atomic refusal: tag v0.1.0 must NOT have moved back either.
        assert_eq!(rev(p, "refs/tags/v0.1.0"), feature_after_agent);
        assert_eq!(rev(p, "refs/heads/feature"), feature_externally_moved);

        // Dirty working tree (both untracked user files and tracked edits) must refuse unless confirm_dirty is true.
        let mut plan = GitWriter::prepare_op_undo(repo_str, 1).expect("re-prepare");
        std::fs::write(p.join("untracked.txt"), "untracked-user-file\n").unwrap();
        let untracked_err = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect_err("untracked user file must require confirm_dirty");
        assert!(
            untracked_err
                .message()
                .to_lowercase()
                .contains("uncommitted")
                || untracked_err.message().to_lowercase().contains("dirty"),
            "expected dirty confirmation error for untracked user file, got: {}",
            untracked_err.message()
        );
        std::fs::remove_file(p.join("untracked.txt")).unwrap();

        std::fs::write(p.join("feature.txt"), "dirty-edit\n").unwrap();
        let dirty_err = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect_err("dirty tree must require confirm_dirty");
        assert!(
            dirty_err.message().to_lowercase().contains("uncommitted")
                || dirty_err.message().to_lowercase().contains("dirty"),
            "expected dirty confirmation error, got: {}",
            dirty_err.message()
        );

        // With confirm_dirty = true, CAS restores every recorded ref and logs before_ref/after_ref.
        plan.confirm_dirty = true;
        let outcome = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect("confirmed undo must succeed");
        assert_eq!(outcome.seq, 1);
        assert_eq!(outcome.op_ref, "refs/gitpulse/ops/1");
        assert_eq!(outcome.restored_refs, 3);
        assert_eq!(
            outcome.head_before.as_deref(),
            Some(feature_externally_moved.as_str())
        );
        assert_eq!(outcome.head_after.as_deref(), Some(feature_before.as_str()));
        assert_eq!(rev(p, "refs/heads/main"), main_before);
        assert_eq!(rev(p, "refs/heads/feature"), feature_before);
        assert_eq!(rev(p, "refs/tags/v0.1.0"), main_before);
        assert_eq!(
            std::fs::read_to_string(p.join("feature.txt")).unwrap(),
            "feat-1\n"
        );

        let page = crate::ledger::query_readonly_page(
            repo_str,
            &crate::ledger::EventQuery {
                action: Some(crate::ledger::OP_UNDO_ACTION.to_string()),
                descending: true,
                limit: 5,
                ..Default::default()
            },
            64 * 1024,
        )
        .expect("query undo row")
        .expect("ledger exists");
        assert_eq!(page.events.len(), 1);
        let row = &page.events[0];
        assert_eq!(
            row.before_ref.as_deref(),
            Some(feature_externally_moved.as_str())
        );
        assert_eq!(row.after_ref.as_deref(), Some(feature_before.as_str()));
        let detail = row.detail_json.as_deref().unwrap_or("");
        assert!(
            detail.contains("\"occurred_at\""),
            "detail missing occurred_at: {detail}"
        );
        assert!(
            detail.contains("\"kind\":\"undo\""),
            "detail missing kind: {detail}"
        );
    }

    #[test]
    fn undo_op_snapshot_restores_pre_op_stash_and_handles_conflicts_fail_closed() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);

        std::fs::write(p.join("tracked.txt"), "base\n").unwrap();
        std::fs::write(p.join("staged.txt"), "staged-base\n").unwrap();
        git_in(p, &["add", "--", "tracked.txt", "staged.txt"]);
        git_in(p, &["commit", "-q", "-m", "base"]);
        let base_oid = rev(p, "refs/heads/main");

        // Create both staged and unstaged tracked edits before recording the op snapshot.
        std::fs::write(p.join("staged.txt"), "pre-op-staged\n").unwrap();
        git_in(p, &["add", "--", "staged.txt"]);
        std::fs::write(p.join("tracked.txt"), "pre-op-unstaged\n").unwrap();

        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();

        let snap = GitWriter::record_op_snapshot(
            repo_str,
            "git reset --hard",
            Some("sess-stash"),
            None,
            &OpAsk::default(),
        )
        .expect("record snapshot with stash");
        let stash_oid = snap
            .stash_oid
            .clone()
            .expect("dirty tracked tree must capture stash_oid");

        // Simulate destructive agent git op wiping dirty edits and advancing branch.
        git_in(p, &["reset", "--hard", "HEAD"]);
        std::fs::write(p.join("tracked.txt"), "post-op-committed\n").unwrap();
        git_in(p, &["add", "--", "tracked.txt"]);
        git_in(p, &["commit", "-q", "-m", "post-op commit"]);
        assert_ne!(rev(p, "refs/heads/main"), base_oid);

        let plan = GitWriter::prepare_op_undo(repo_str, snap.seq).expect("prepare undo");
        let outcome = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect("undo must restore refs AND pre-op stash");
        assert_eq!(outcome.head_after.as_deref(), Some(base_oid.as_str()));
        assert_eq!(rev(p, "refs/heads/main"), base_oid);
        assert_eq!(
            std::fs::read_to_string(p.join("tracked.txt")).unwrap(),
            "pre-op-unstaged\n",
            "unstaged pre-op worktree edit must be restored"
        );
        assert_eq!(
            std::fs::read_to_string(p.join("staged.txt")).unwrap(),
            "pre-op-staged\n",
            "staged pre-op edit must be restored"
        );
        let cached = git_text(p, &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(
            cached.trim(),
            "staged.txt",
            "staged index state must be preserved by --index"
        );

        // Now verify fail-closed conflict handling without dropping the stash:
        // record a snapshot with a newly staged file `new_staged.txt`, reset,
        // then create an untracked `new_staged.txt` that collides on stash apply.
        git_in(p, &["reset", "--hard", "HEAD"]);
        std::fs::write(p.join("new_staged.txt"), "from-stash\n").unwrap();
        git_in(p, &["add", "--", "new_staged.txt"]);
        let snap2 = GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git reset --hard",
            None,
            None,
            1_700_000_020_000,
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("record snapshot 2");
        let stash2_oid = snap2.stash_oid.clone().expect("stash2");
        git_in(p, &["reset", "--hard", "HEAD"]);
        std::fs::write(p.join("new_staged.txt"), "untracked-collision\n").unwrap();

        let mut plan2 = GitWriter::prepare_op_undo(repo_str, snap2.seq).expect("prepare undo 2");
        plan2.confirm_dirty = true;
        let err = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan2, &mut |_| Ok(()))
            .expect_err("colliding untracked file must fail closed on stash apply");
        assert!(
            err.message().contains(&stash2_oid),
            "failure must name preserved stash oid: {}",
            err.message()
        );
        // Stash commit remains pinned in op ref and untracked collision was not clobbered.
        git_in(p, &["cat-file", "-e", &format!("{stash2_oid}^{{commit}}")]);
        assert_eq!(
            std::fs::read_to_string(p.join("new_staged.txt")).unwrap(),
            "untracked-collision\n"
        );
        // Original stash_oid from snap 1 also stays reachable.
        git_in(p, &["cat-file", "-e", &format!("{stash_oid}^{{commit}}")]);
    }

    #[test]
    fn undo_op_snapshot_deletes_post_snapshot_created_branches_and_tags_preserving_gitpulse_and_remotes(
    ) {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);

        std::fs::write(p.join("base.txt"), "base\n").unwrap();
        git_in(p, &["add", "--", "base.txt"]);
        git_in(p, &["commit", "-q", "-m", "base"]);
        let main_before = rev(p, "refs/heads/main");
        git_in(p, &["tag", "v0.1.0", "refs/heads/main"]);

        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();

        let snap = GitWriter::record_op_snapshot(
            repo_str,
            "git checkout -b post-snap-branch",
            None,
            None,
            &OpAsk::default(),
        )
        .expect("record snapshot");

        // Create branch + tag + protected/external refs AFTER the snapshot.
        git_in(p, &["checkout", "-q", "-b", "post-snap-branch"]);
        std::fs::write(p.join("post.txt"), "post\n").unwrap();
        git_in(p, &["add", "--", "post.txt"]);
        git_in(p, &["commit", "-q", "-m", "post-snap"]);
        let post_oid = rev(p, "refs/heads/post-snap-branch");
        git_in(p, &["tag", "v0.2.0", &post_oid]);
        git_in(
            p,
            &["update-ref", "refs/remotes/origin/keep-me", &main_before],
        );
        git_in(p, &["update-ref", "refs/gitpulse/green/main", &main_before]);

        let plan = GitWriter::prepare_op_undo(repo_str, snap.seq).expect("prepare undo");
        let outcome = GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect("undo must delete post-snapshot branches/tags");
        assert_eq!(outcome.head_after.as_deref(), Some(main_before.as_str()));
        assert_eq!(rev(p, "refs/heads/main"), main_before);
        assert_eq!(rev(p, "refs/tags/v0.1.0"), main_before);

        // Post-snapshot created branch & tag must be deleted.
        assert!(
            git_text(p, &["rev-parse", "--verify", "refs/heads/post-snap-branch"]).is_err(),
            "post-snapshot branch must be deleted on undo"
        );
        assert!(
            git_text(p, &["rev-parse", "--verify", "refs/tags/v0.2.0"]).is_err(),
            "post-snapshot tag must be deleted on undo"
        );
        // Protected / external namespaces must remain untouched.
        assert_eq!(rev(p, "refs/remotes/origin/keep-me"), main_before);
        assert_eq!(rev(p, "refs/gitpulse/green/main"), main_before);
        // HEAD symbolic ref restored to main.
        let head_sym = git_text(p, &["symbolic-ref", "-q", "HEAD"]).unwrap();
        assert_eq!(head_sym.trim(), "refs/heads/main");
    }

    #[test]
    fn cross_platform_serve_op_record_fields_records_and_enforces_deadline() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);
        std::fs::write(p.join("f.txt"), "1\n").unwrap();
        git_in(p, &["add", "--", "f.txt"]);
        git_in(p, &["commit", "-q", "-m", "one"]);
        let repo_str = p.canonicalize().unwrap().to_string_lossy().into_owned();

        let ok = GitWriter::serve_op_record_fields(
            "xplat-1",
            &repo_str,
            "git rebase main",
            None,
            None,
            Instant::now(),
            Duration::from_secs(5),
        )
        .expect("serve_op_record_fields ok");
        assert_eq!(ok["snapshotted"], true, "{ok}");
        assert_eq!(ok["seq"], 1);

        let expired_send = Instant::now() - Duration::from_secs(5);
        let late = GitWriter::serve_op_record_fields(
            "xplat-2",
            &repo_str,
            "git reset --hard",
            None,
            None,
            expired_send,
            Duration::from_secs(1),
        )
        .expect("serve_op_record_fields deadline answer");
        assert_eq!(late["snapshotted"], false, "{late}");
        assert!(late["error"].as_str().unwrap_or("").contains("deadline"));
    }

    #[test]
    fn op_log_evicts_oldest_over_cap_expires_old_and_never_writes_git_config() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);

        std::fs::write(p.join("file.txt"), "one\n").unwrap();
        git_in(p, &["add", "--", "file.txt"]);
        git_in(p, &["commit", "-q", "-m", "one"]);

        let config_path = p.join(".git").join("config");
        let config_before = std::fs::read(&config_path).expect("read .git/config");
        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();

        // Write 5 snapshots with cap = 3 -> only ops 3, 4, 5 survive (oldest 1, 2 evicted).
        for idx in 1..=5_u64 {
            GitWriter::record_op_snapshot_with_limits(
                repo_str,
                &format!("git commit --allow-empty -m op-{idx}"),
                None,
                None,
                (1_700_000_000 + idx * 10) * 1000,
                3,
                3600,
            )
            .expect("record bounded snapshot");
        }
        let listed = GitWriter::list_op_snapshots(repo_str, 50).expect("list snapshots");
        let seqs: Vec<u64> = listed.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![5, 4, 3], "oldest ops over cap must be evicted");

        // Advance time beyond expiry and add op 6 -> ops 3..5 expire and are pruned cleanly.
        let future_ms = (1_700_000_050 + 3600 + 60) * 1000;
        let fresh = GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git rebase main",
            None,
            None,
            future_ms,
            MAX_OPS,
            3600,
        )
        .expect("record fresh snapshot");
        assert_eq!(fresh.seq, 6);

        let after_expiry = GitWriter::list_op_snapshots(repo_str, 50).expect("list after expiry");
        let after_seqs: Vec<u64> = after_expiry.entries.iter().map(|e| e.seq).collect();
        assert_eq!(after_seqs, vec![6], "expired snapshots must be pruned");

        // Verify .git/config bytes were never touched by snapshot creation, eviction, or expiry.
        let config_after = std::fs::read(&config_path).expect("read .git/config after prune");
        assert_eq!(
            config_after, config_before,
            "pruning must write no .git/config"
        );
    }

    /// Listing and pruning used to start one git process per snapshot. What
    /// cannot be read as a snapshot is not listed, and is not taken for expired.
    #[test]
    fn op_snapshots_are_read_in_one_process_and_unreadable_ones_never_expire() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);
        std::fs::write(p.join("file.txt"), "one\n").unwrap();
        git_in(p, &["add", "--", "file.txt"]);
        git_in(p, &["commit", "-q", "-m", "one"]);
        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();

        for idx in 1..=6_u64 {
            GitWriter::record_op_snapshot_with_limits(
                repo_str,
                &format!("git commit --allow-empty -m op-{idx}"),
                None,
                None,
                (1_700_000_000 + idx * 10) * 1000,
                MAX_OPS,
                OP_EXPIRY_SECS,
            )
            .expect("record snapshot");
        }
        // 98 carries snapshot 1's payload, whose number is not its own; the
        // message of 99 is no payload at all.
        git_in(
            p,
            &["update-ref", "refs/gitpulse/ops/98", "refs/gitpulse/ops/1"],
        );
        git_in(p, &["update-ref", "refs/gitpulse/ops/99", "HEAD"]);
        let reads = |labels: &[String]| {
            labels
                .iter()
                .filter(|label| label.contains("cat-file"))
                .count()
        };

        let (listed, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::list_op_snapshots(repo_str, 50).expect("list snapshots")
        });
        let seqs: Vec<u64> = listed.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![6, 5, 4, 3, 2, 1]);
        assert_eq!(reads(&labels), 1, "{labels:?}");

        // An hour after snapshot 4, so 1 to 3 have expired.
        let now_secs = 1_700_000_040 + 3600;
        let (removed, labels) = crate::engine::process::spawn_labels_during(|| {
            GitWriter::prune_op_snapshots(repo_str, now_secs, MAX_OPS, 3600).expect("prune")
        });
        assert_eq!(removed, 3);
        assert_eq!(reads(&labels), 1, "{labels:?}");
        let left: Vec<u64> = list_op_ref_tips(&repo_canon)
            .unwrap()
            .into_iter()
            .map(|(seq, _, _)| seq)
            .collect();
        assert_eq!(left, vec![4, 5, 6, 98, 99]);
    }

    #[test]
    fn a_snapshot_whose_next_id_is_taken_meanwhile_lands_on_a_new_id_and_leaves_the_other_ref_alone(
    ) {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);
        std::fs::write(p.join("file.txt"), "one\n").unwrap();
        git_in(p, &["add", "--", "file.txt"]);
        git_in(p, &["commit", "-q", "-m", "one"]);
        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();
        let head = git_text(p, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Another process takes ids 1 and 2 after this snapshot has listed the
        // existing refs (none) and chosen 1.
        for seq in [1, 2] {
            op_snapshot_test_races()
                .lock()
                .unwrap()
                .push((repo_canon.clone(), seq));
        }
        let snap = GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git commit --allow-empty -m raced",
            None,
            None,
            1_700_000_000_000,
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("a taken id is retried, not reported as a failed snapshot");
        assert_eq!(snap.seq, 3);
        assert_eq!(snap.op_ref, "refs/gitpulse/ops/3");
        for taken in ["refs/gitpulse/ops/1", "refs/gitpulse/ops/2"] {
            assert_eq!(
                git_text(p, &["rev-parse", taken]).unwrap().trim(),
                head,
                "{taken} belongs to the other writer and must be untouched"
            );
        }
    }

    /// A repository holding an expired snapshot 1 whose ref cannot be deleted:
    /// a leftover `refs/gitpulse/ops/1.lock` makes `git update-ref -d` fail for
    /// real, the way a concurrent or crashed git does. The next snapshot's
    /// prune must evict snapshot 1, so it fails after the new ref is written.
    fn repo_with_unprunable_expired_snapshot() -> (tempfile::TempDir, String) {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);
        std::fs::write(p.join("file.txt"), "one\n").unwrap();
        git_in(p, &["add", "--", "file.txt"]);
        git_in(p, &["commit", "-q", "-m", "one"]);
        let repo = p.canonicalize().unwrap().to_string_lossy().into_owned();

        GitWriter::record_op_snapshot_with_limits(
            &repo,
            "git commit --allow-empty -m old",
            None,
            None,
            1_700_000_000_000,
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("record the old snapshot");
        std::fs::write(p.join(".git/refs/gitpulse/ops/1.lock"), b"").expect("plant ref lock");
        (dir, repo)
    }

    #[test]
    fn a_prune_failure_after_the_snapshot_ref_is_written_still_reports_the_snapshot() {
        let (_dir, repo) = repo_with_unprunable_expired_snapshot();

        let summary = GitWriter::record_op_snapshot_with_limits(
            &repo,
            "git rebase main",
            None,
            None,
            crate::ledger::ids::now_millis(),
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("the snapshot exists once its ref is written, so the call succeeds");
        assert_eq!(summary.seq, 2);
        assert_eq!(summary.op_ref, "refs/gitpulse/ops/2");
        let listed = GitWriter::list_op_snapshots(&repo, 50).expect("list snapshots");
        let seqs: Vec<u64> = listed.entries.iter().map(|e| e.seq).collect();
        assert_eq!(
            seqs,
            vec![2, 1],
            "the new ref exists; the locked one stayed"
        );

        let page = crate::ledger::query_readonly_page(
            &repo,
            &crate::ledger::EventQuery {
                descending: true,
                limit: 10,
                ..Default::default()
            },
            64 * 1024,
        )
        .expect("query ledger")
        .expect("ledger exists");
        let row = page
            .events
            .iter()
            .find(|row| row.object.as_deref() == Some("refs/gitpulse/ops/2"))
            .expect("the snapshot's own ledger row is written");
        let detail = row.detail_json.as_deref().unwrap_or_default();
        assert!(
            detail.contains("\"prune_error\"") && detail.contains("refs/gitpulse/ops/1"),
            "the row must carry the prune failure: {detail}"
        );
        assert!(
            page.events
                .iter()
                .all(|row| row.object.as_deref() != Some("unsnapshotted")),
            "an existing snapshot must not be logged as unsnapshotted"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn serve_op_record_answers_snapshotted_when_only_the_prune_failed() {
        let (_dir, repo) = repo_with_unprunable_expired_snapshot();
        let request = crate::desktop::instance::Request::RecordGitOp {
            id: "op-1".to_string(),
            cwd: repo.clone(),
            command: "git reset --hard HEAD".to_string(),
            session_id: None,
            task_id: None,
        };

        let answer = GitWriter::serve_op_record(&request, Instant::now()).expect("served");
        assert_eq!(answer["snapshotted"], true, "answer: {answer}");
        assert_eq!(answer["seq"], 2);
        assert_eq!(answer["op_ref"], "refs/gitpulse/ops/2");

        let page = crate::ledger::query_readonly_page(
            &repo,
            &crate::ledger::EventQuery {
                descending: true,
                limit: 10,
                ..Default::default()
            },
            64 * 1024,
        )
        .expect("query ledger")
        .expect("ledger exists");
        assert!(
            page.events
                .iter()
                .all(|row| row.object.as_deref() != Some("unsnapshotted")),
            "no unsnapshotted row for a snapshot that exists"
        );
        assert!(
            page.events.iter().any(|row| {
                row.object.as_deref() == Some("refs/gitpulse/ops/2")
                    && row
                        .detail_json
                        .as_deref()
                        .unwrap_or_default()
                        .contains("\"prune_error\"")
            }),
            "the prune failure is recorded on the snapshot's row"
        );
    }

    #[test]
    fn op_snapshot_pins_over_64_branches_across_gc_prune_and_restores_branch_75() {
        let dir = repo_on("main");
        let p = dir.path();
        git_in(p, &["config", "user.name", "Ada"]);
        git_in(p, &["config", "user.email", "ada@gitpulse.dev"]);
        git_in(p, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(p);

        std::fs::write(p.join("base.txt"), "base\n").unwrap();
        git_in(p, &["add", "--", "base.txt"]);
        git_in(p, &["commit", "-q", "-m", "base"]);
        let base_oid = rev(p, "refs/heads/main");

        // Create 80 branches with unique commits (> 64 parent cap).
        let mut branch_oids = Vec::new();
        for idx in 0..80_usize {
            let branch = format!("topic-{idx:02}");
            git_in(p, &["checkout", "-q", "-b", &branch, &base_oid]);
            std::fs::write(p.join("topic.txt"), format!("topic {idx}\n")).unwrap();
            git_in(p, &["add", "--", "topic.txt"]);
            git_in(p, &["commit", "-q", "-m", &format!("topic-{idx:02}")]);
            branch_oids.push((branch, rev(p, &format!("refs/heads/topic-{idx:02}"))));
        }
        git_in(p, &["checkout", "-q", "main"]);

        let repo_canon = p.canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();
        let snap = GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git branch -D topic-74",
            None,
            None,
            1_700_000_050_000,
            MAX_OPS,
            OP_EXPIRY_SECS,
        )
        .expect("op snapshot with 80 branches must succeed");
        assert!(snap.refs.len() >= 81, "expected main + 80 topic branches");

        // Every commit in the snapshot / gc-pin chain must stay <= 64 parents.
        let parent_line = git_text(
            p,
            &["rev-list", "--no-walk", "--parents", &snap.snapshot_oid],
        )
        .expect("inspect snapshot parents");
        let direct_parents: Vec<&str> = parent_line.split_whitespace().skip(1).collect();
        assert_eq!(direct_parents.len(), OP_SNAPSHOT_PARENT_CAP);
        let head_pin = *direct_parents.last().expect("head pin parent");
        let pin_msg = git_text(p, &["log", "-n", "1", "--format=%s", head_pin]).expect("pin msg");
        assert_eq!(pin_msg.trim(), "waylode op-snapshot gc-pin");

        // Delete branch #75 (0-based topic-74) and prune all unreachable objects.
        let (target_branch, target_oid) = &branch_oids[74];
        git_in(p, &["branch", "-D", target_branch]);
        git_in(p, &["reflog", "expire", "--expire=now", "--all"]);
        git_in(p, &["gc", "--prune=now", "-q"]);

        // Undo must restore branch #75 intact with zero missing objects.
        let mut plan = GitWriter::prepare_op_undo(repo_str, snap.seq).expect("prepare undo");
        plan.confirm_dirty = true;
        GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect("undo must restore branch #75 after git gc --prune=now");
        assert_eq!(
            rev(p, &format!("refs/heads/{target_branch}")),
            *target_oid,
            "branch #75 tip must match pre-gc commit"
        );
        git_in(p, &["fsck", "--full", "--no-dangling"]);
    }

    #[test]
    fn stack_metadata_delete_and_rename_branch_updates_and_cleans_children() {
        let dir = repo_on("main");
        let p = dir.path();
        let path_str = p.to_str().unwrap();
        let main_tip = commit_file(p, "seed.txt");

        GitWriter::create_branch(path_str, "feat-parent", None).expect("create parent");
        git_in(p, &["checkout", "-q", "feat-parent"]);
        let parent_tip = commit_file(p, "parent.txt");

        GitWriter::create_branch(path_str, "feat-child", None).expect("create child");
        git_in(p, &["checkout", "-q", "feat-child"]);
        commit_file(p, "child.txt");

        GitWriter::create_branch(path_str, "feat-grandchild", None).expect("create grandchild");
        git_in(p, &["checkout", "-q", "main"]);

        let meta = GitWriter::read_stack_metadata(p).expect("read stack metadata");
        assert!(p.join(".git/gitpulse/stacks.json").is_file());
        let git_cfg = std::fs::read_to_string(p.join(".git/config")).unwrap();
        assert!(!git_cfg.contains("waylodeParent"));
        assert!(!git_cfg.contains("waylodeBaseOid"));
        assert_eq!(meta["feat-parent"].parent_branch, "main");
        assert_eq!(
            meta["feat-parent"].base_oid.as_deref(),
            Some(main_tip.as_str())
        );
        assert_eq!(meta["feat-child"].parent_branch, "feat-parent");
        assert_eq!(
            meta["feat-child"].base_oid.as_deref(),
            Some(parent_tip.as_str())
        );
        assert_eq!(meta["feat-grandchild"].parent_branch, "feat-child");

        // Renaming feat-parent -> feat-auth must preserve feat-auth's own parent
        // AND update feat-child's waylodeParent to feat-auth.
        GitWriter::rename_branch(path_str, "feat-parent", "feat-auth").expect("rename parent");
        let after_rename = GitWriter::read_stack_metadata(p).expect("read after rename");
        assert!(!after_rename.contains_key("feat-parent"));
        assert_eq!(after_rename["feat-auth"].parent_branch, "main");
        assert_eq!(after_rename["feat-child"].parent_branch, "feat-auth");
        assert_eq!(
            after_rename["feat-child"].base_oid.as_deref(),
            Some(parent_tip.as_str())
        );

        // Force-deleting feat-child must remove feat-child's config keys AND
        // reparent feat-grandchild to feat-auth (feat-child's parent).
        GitWriter::delete_branch(path_str, "feat-child", true).expect("delete child");
        let after_delete = GitWriter::read_stack_metadata(p).expect("read after delete");
        assert!(!after_delete.contains_key("feat-child"));
        assert_eq!(after_delete["feat-grandchild"].parent_branch, "feat-auth");

        // Force-deleting feat-auth (parent = main) reparents feat-grandchild -> main;
        // clearing feat-grandchild removes all keys cleanly.
        GitWriter::delete_branch(path_str, "feat-auth", true).expect("delete feat-auth");
        let after_delete2 = GitWriter::read_stack_metadata(p).expect("read after delete2");
        assert_eq!(after_delete2["feat-grandchild"].parent_branch, "main");
        GitWriter::delete_branch(path_str, "feat-grandchild", true).expect("delete grandchild");
        assert!(GitWriter::read_stack_metadata(p).unwrap().is_empty());
        assert!(!p.join(".git/gitpulse/stacks.json").exists());
    }

    #[test]
    fn stack_metadata_retains_child_after_parent_amend_in_hierarchy() {
        let dir = repo_on("main");
        let p = dir.path();
        let path_str = p.to_str().unwrap();
        crate::test_support::trust_repo(p);
        commit_file(p, "m0.txt");

        GitWriter::create_branch(path_str, "feat-parent", None).expect("create parent");
        git_in(p, &["checkout", "-q", "feat-parent"]);
        commit_file(p, "p.txt");

        GitWriter::create_branch(path_str, "feat-child", None).expect("create child");
        git_in(p, &["checkout", "-q", "feat-child"]);
        commit_file(p, "c.txt");

        // Amend feat-parent so its tip OID changes and feat-child no longer sits
        // on feat-parent's literal tip.
        git_in(p, &["checkout", "-q", "feat-parent"]);
        std::fs::write(p.join("p.txt"), "amended parent\n").unwrap();
        git_in(p, &["add", "p.txt"]);
        git_in(p, &["commit", "--amend", "-q", "-m", "amended parent"]);
        git_in(p, &["checkout", "-q", "main"]);

        let branches = crate::engine::GitReader::list_branches(path_str).unwrap();
        let mut branch_tips = HashMap::new();
        for b in branches.iter().filter(|b| !b.is_remote) {
            branch_tips.insert(b.name.clone(), b.tip_commit_id.clone());
        }
        let raw_commits =
            crate::engine::GitReader::read_commit_history(path_str, 50, None).unwrap();
        let mut commit_parents = HashMap::new();
        for c in raw_commits {
            commit_parents.insert(c.id, c.parent_ids);
        }
        let persisted = GitWriter::read_stack_metadata(p).unwrap();
        let nodes = crate::stack::StackTreeEngine::build_stack_hierarchy_with_metadata(
            &branch_tips,
            &commit_parents,
            "main",
            &persisted,
        );
        let child = nodes
            .iter()
            .find(|n| n.branch_name == "feat-child")
            .expect("feat-child node");
        assert_eq!(child.parent_branch_name.as_deref(), Some("feat-parent"));
        assert_eq!(child.commit_count_ahead_of_parent, 1);

        // Also verify cmd_get_stack_hierarchy uses persisted metadata end-to-end.
        let payload = tauri::async_runtime::block_on(crate::commands::cmd_get_stack_hierarchy(
            path_str.to_string(),
        ))
        .expect("cmd_get_stack_hierarchy");
        let ipc_child = payload
            .nodes
            .iter()
            .find(|n| n.branch_name == "feat-child")
            .expect("ipc child");
        assert_eq!(ipc_child.parent_branch_name.as_deref(), Some("feat-parent"));
    }
}

/// A move that does not happen leaves no new folder behind.
#[cfg(test)]
mod move_path_leftovers {
    use super::tests::{configure_identity, init_repo_with_commit};
    use super::*;
    use crate::procguard::LockedSpawn;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.name", "t"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            crate::test_support::git_in(dir.path(), &args);
        }
        std::fs::write(dir.path().join("t.txt"), "x\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "."]);
        crate::test_support::git_in(dir.path(), &["commit", "-qm", "base"]);
        dir
    }

    /// A gate that lets the move through, then takes the index lock so
    /// `git mv` fails after the destination folders exist.
    fn lock_gate(dir: &tempfile::TempDir) -> impl FnOnce(&MovePlan) -> Result<(), CommandError> {
        let lock = dir.path().join(".git/index.lock");
        move |_| {
            std::fs::write(&lock, "").unwrap();
            Ok(())
        }
    }

    fn mv(
        dir: &tempfile::TempDir,
        to: &str,
        gate: impl FnOnce(&MovePlan) -> Result<(), CommandError>,
    ) -> Result<MovePlan, CommandError> {
        GitWriter::move_path(dir.path().to_str().unwrap(), "t.txt", to, gate)
    }

    #[test]
    fn a_gate_refusal_leaves_no_new_folder() {
        let dir = repo();
        let result = mv(&dir, "a/b/t.txt", |_| Err("refused".into()));
        assert!(result.is_err());
        assert!(!dir.path().join("a").exists());
        assert!(dir.path().join("t.txt").exists());
    }

    #[test]
    fn a_failed_git_mv_removes_every_folder_it_created() {
        let dir = repo();
        let result = mv(&dir, "a/b/t.txt", lock_gate(&dir));
        std::fs::remove_file(dir.path().join(".git/index.lock")).ok();
        assert!(result.is_err());
        assert!(!dir.path().join("a").exists(), "a/ left behind");
        assert!(dir.path().join("t.txt").exists());
    }

    #[test]
    fn a_folder_that_existed_before_survives_a_failed_move() {
        let dir = repo();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let result = mv(&dir, "a/b/t.txt", lock_gate(&dir));
        std::fs::remove_file(dir.path().join(".git/index.lock")).ok();
        assert!(result.is_err());
        assert!(dir.path().join("a").is_dir(), "pre-existing a/ was removed");
        assert!(!dir.path().join("a/b").exists(), "a/b/ left behind");
    }

    #[test]
    fn a_non_empty_pre_existing_folder_is_never_removed() {
        let dir = repo();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("a/b/keep.txt"), "k").unwrap();
        let result = mv(&dir, "a/b/t.txt", lock_gate(&dir));
        std::fs::remove_file(dir.path().join(".git/index.lock")).ok();
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b/keep.txt")).unwrap(),
            "k"
        );
    }

    #[test]
    fn a_level_a_neighbour_created_first_is_not_recorded_as_ours() {
        let dir = repo();
        // Canonical, as every path `move_path` hands the pinned walk is.
        let base = dir.path().canonicalize().unwrap();
        let a = base.join("a");
        let ab = a.join("b");
        std::fs::create_dir(&a).unwrap();
        let mut created = Vec::new();
        create_destination_parents(&ab.join("t.txt"), &mut created).expect("create");
        assert_eq!(created, vec![ab]);
        assert!(a.is_dir());
    }

    /// An untracked file at `u.txt`, beside the tracked `t.txt` of [`repo`].
    fn untracked_move(
        dir: &tempfile::TempDir,
        from: &str,
        to: &str,
        gate: impl FnOnce(&MovePlan) -> Result<(), CommandError>,
    ) -> Result<MovePlan, CommandError> {
        GitWriter::move_path(dir.path().to_str().unwrap(), from, to, gate)
    }

    /// The gate runs after the existence check and before the rename, so a
    /// destination created inside it is exactly the late arrival the pinned
    /// no-replace rename must not overwrite (`std::fs::rename` replaced it).
    #[test]
    fn an_untracked_move_does_not_overwrite_a_destination_that_appeared_after_the_check() {
        let dir = repo();
        std::fs::write(dir.path().join("u.txt"), "mine").unwrap();
        let late = dir.path().join("late.txt");
        let late_in_gate = late.clone();
        let result = untracked_move(&dir, "u.txt", "late.txt", move |plan| {
            assert!(matches!(plan, MovePlan::Untracked { .. }));
            std::fs::write(&late_in_gate, "theirs").unwrap();
            Ok(())
        });
        assert!(result.is_err(), "the move replaced a late destination");
        assert_eq!(std::fs::read_to_string(&late).unwrap(), "theirs");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("u.txt")).unwrap(),
            "mine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_untracked_move_refuses_a_destination_folder_swapped_for_a_link_after_the_check() {
        let dir = repo();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("u.txt"), "mine").unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let (a, parked, target) = (
            dir.path().join("a"),
            dir.path().join("a.parked"),
            outside.path().to_path_buf(),
        );
        let result = untracked_move(&dir, "u.txt", "a/b/u.txt", move |_| {
            std::fs::rename(&a, &parked).unwrap();
            std::os::unix::fs::symlink(&target, &a).unwrap();
            Ok(())
        });
        assert!(result.is_err(), "the move followed the swapped link");
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "something was created or moved outside the repository"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("u.txt")).unwrap(),
            "mine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_untracked_move_refuses_a_source_folder_swapped_for_a_link_after_the_check() {
        let dir = repo();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("u.txt"), "outside").unwrap();
        std::fs::create_dir(dir.path().join("s")).unwrap();
        std::fs::write(dir.path().join("s/u.txt"), "mine").unwrap();
        let (s, parked, target) = (
            dir.path().join("s"),
            dir.path().join("s.parked"),
            outside.path().to_path_buf(),
        );
        let result = untracked_move(&dir, "s/u.txt", "moved.txt", move |_| {
            std::fs::rename(&s, &parked).unwrap();
            std::os::unix::fs::symlink(&target, &s).unwrap();
            Ok(())
        });
        assert!(result.is_err(), "the move followed the swapped source link");
        assert!(outside.path().join("u.txt").exists());
        assert!(!dir.path().join("moved.txt").exists());
    }

    #[test]
    fn a_successful_move_keeps_the_folders_it_created() {
        let dir = repo();
        mv(&dir, "a/b/t.txt", |_| Ok(())).expect("move");
        assert!(dir.path().join("a/b/t.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn stacks_file_behind_a_symlinked_directory_or_a_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(
            elsewhere.join("stacks.json"),
            r#"{"branches":{"feat/a":{"parent":"main","base_oid":null}}}"#,
        )
        .unwrap();
        // `<common>/gitpulse` pointing somewhere else: an inert repository
        // must not steer the read out of its own Git directory.
        let linked_dir = dir.path().join("gitpulse");
        std::os::unix::fs::symlink(&elsewhere, &linked_dir).unwrap();
        let err = GitWriter::read_stacks_file(&linked_dir.join("stacks.json"))
            .expect_err("a symlinked stacks directory is refused");
        assert!(err.message().contains("not a real directory"), "{err:?}");

        // The file itself as a symlink stays refused, now by the no-follow open.
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("stacks.json"), real.join("stacks.json"))
            .unwrap();
        let err = GitWriter::read_stacks_file(&real.join("stacks.json"))
            .expect_err("a symlinked stacks file is refused");
        assert!(err.message().contains("non-regular"), "{err:?}");

        // A missing directory or file is still "no stacks", not an error.
        let missing = dir.path().join("absent").join("stacks.json");
        assert!(GitWriter::read_stacks_file(&missing)
            .unwrap()
            .branches
            .is_empty());
        assert!(GitWriter::read_stacks_file(&real.join("other.json"))
            .unwrap()
            .branches
            .is_empty());
    }

    #[test]
    fn stacks_file_reads_legacy_unversioned_stamps_v1_and_refuses_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stacks.json");
        // Legacy unversioned file (no `version` key).
        std::fs::write(
            &path,
            r#"{"branches":{"feat/a":{"parent":"main","base_oid":null}}}"#,
        )
        .unwrap();
        let loaded = GitWriter::read_stacks_file(&path).unwrap();
        assert_eq!(loaded.version, STACKS_SCHEMA_VERSION);
        assert_eq!(loaded.branches["feat/a"].parent, "main");

        // Writing stamps `"version": 1`.
        GitWriter::write_stacks_file_atomic(&path, &loaded).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], serde_json::json!(STACKS_SCHEMA_VERSION));

        // Newer version 2 is refused without modifying the file.
        let future = r#"{"version":2,"branches":{"feat/a":{"parent":"main","future_field":true}}}"#;
        std::fs::write(&path, future).unwrap();
        let err = GitWriter::read_stacks_file(&path)
            .expect_err("future stacks.json version must be refused");
        assert!(
            err.message().contains("newer than this build supports"),
            "{err:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
    }

    fn init_config_test_repo() -> tempfile::TempDir {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::TempDir::new().unwrap();
        let out = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(out.status.success());
        crate::test_support::trust_repo(dir.path());
        std::fs::write(dir.path().join("tracked.txt"), "base\n").unwrap();
        let add = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "add",
                "--",
                "tracked.txt",
            ])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git add");
        assert!(add.status.success());
        let commit = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-q",
                "-m",
                "init",
            ])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git commit");
        assert!(commit.status.success());
        dir
    }

    #[test]
    fn repo_config_lists_sets_unsets_and_rejects_blocked_keys() {
        let dir = init_config_test_repo();
        let path = dir.path().to_str().unwrap();

        // Blocked executable, hook, and credential keys must be refused before spawning git.
        for blocked in [
            "core.hooksPath",
            "core.sshCommand",
            "core.fsmonitor",
            "credential.helper",
            "credential.https://example.com.helper",
            "alias.co",
            "filter.lfs.clean",
            "diff.custom.textconv",
            "merge.custom.driver",
            "include.path",
            "includeIf.gitdir:/tmp/.path",
            "gpg.program",
            // Keys a denylist of known program-runners missed: each runs a
            // program or redirects where Git connects and sends credentials.
            "core.alternateRefsCommand",
            "core.worktree",
            "pager.log",
            "interactive.diffFilter",
            "gpg.ssh.defaultKeyCommand",
            "mergetool.x.path",
            "difftool.x.path",
            "browser.x.path",
            "submodule.x.update",
            "remote.origin.url",
            "remote.origin.vcs",
            "remote.origin.proxy",
            "protocol.ext.allow",
            "url.https://evil.example/.insteadOf",
            "http.proxy",
            "hook.pre-commit.command",
            "sendemail.toCmd",
            "waylode.lockedBranch",
            "gitpulse.lockedBranch",
        ] {
            let set_err = GitWriter::set_repo_config_value(path, blocked, "echo pwned")
                .expect_err("blocked key must fail on set");
            assert!(
                set_err.message().contains("not permitted"),
                "{blocked}: {set_err:?}"
            );
            let unset_err = GitWriter::unset_repo_config_value(path, blocked)
                .expect_err("blocked key must fail on unset");
            assert!(
                unset_err.message().contains("not permitted"),
                "{blocked}: {unset_err:?}"
            );
        }

        // An allowlisted key takes only its listed values.
        for (key, value) in [
            ("pull.rebase", "sh -c x"),
            ("fetch.prune", "!touch /tmp/pwned"),
            ("core.autocrlf", "yes please"),
            ("rerere.enabled", ""),
        ] {
            let err = GitWriter::set_repo_config_value(path, key, value)
                .expect_err("an unlisted value must be refused");
            assert!(
                err.message().contains("must be one of"),
                "{key}={value}: {err:?}"
            );
        }
        assert!(
            !std::fs::read_to_string(dir.path().join(".git").join("config"))
                .unwrap()
                .contains("pwned"),
            "no refused key or value reached the config file"
        );

        // Setting and reading curated local keys.
        GitWriter::set_repo_config_value(path, "pull.rebase", "true").unwrap();
        GitWriter::set_repo_config_value(path, "fetch.prune", "true").unwrap();
        GitWriter::set_repo_config_value(path, "rerere.enabled", "true").unwrap();
        GitWriter::set_repo_config_value(path, "user.name", "Ada Lovelace").unwrap();
        GitWriter::set_repo_config_value(path, "user.email", "ada@example.org").unwrap();

        let entries = GitWriter::list_repo_config(path).unwrap();
        let find_local = |k: &str| {
            entries
                .iter()
                .rev()
                .find(|e| e.scope == crate::engine::git_reader::ConfigScope::Local && e.key == k)
                .map(|e| e.value.as_str())
        };
        assert_eq!(find_local("pull.rebase"), Some("true"));
        assert_eq!(find_local("fetch.prune"), Some("true"));
        assert_eq!(find_local("rerere.enabled"), Some("true"));
        assert_eq!(find_local("user.name"), Some("Ada Lovelace"));
        assert_eq!(find_local("user.email"), Some("ada@example.org"));

        // Unsetting removes the local override, and a second unset is an idempotent no-op.
        GitWriter::unset_repo_config_value(path, "pull.rebase").unwrap();
        GitWriter::unset_repo_config_value(path, "pull.rebase").unwrap();
        let after = GitWriter::list_repo_config(path).unwrap();
        assert!(
            !after.iter().any(|e| {
                e.scope == crate::engine::git_reader::ConfigScope::Local && e.key == "pull.rebase"
            }),
            "pull.rebase local override should be removed"
        );
    }

    /// The listing is the panel's six keys and nothing else: a token in a
    /// remote URL, an `http.*.extraheader` and a credential helper set in the
    /// same repository never reach the webview.
    #[test]
    fn list_repo_config_returns_only_editable_keys() {
        use crate::procguard::LockedSpawn;
        let dir = init_config_test_repo();
        let path = dir.path().to_str().unwrap();
        for (key, value) in [
            (
                "remote.origin.url",
                "https://ada:tok-sentinel-value@example.invalid/r.git",
            ),
            (
                "http.https://example.invalid/.extraheader",
                "AUTHORIZATION: bearer tok-sentinel-value",
            ),
            ("credential.helper", "tok-sentinel-value"),
        ] {
            let out = std::process::Command::new("git")
                .args(["config", "--local", key, value])
                .current_dir(dir.path())
                .output_locked()
                .expect("spawn git config");
            assert!(out.status.success(), "seed {key}");
        }
        GitWriter::set_repo_config_value(path, "user.name", "Ada Lovelace").unwrap();

        let entries = GitWriter::list_repo_config(path).unwrap();
        assert!(
            entries
                .iter()
                .all(|e| !e.value.contains("tok-sentinel-value")),
            "a credential-bearing value crossed IPC: {entries:?}"
        );
        assert!(
            entries.iter().all(|e| GitWriter::REPO_CONFIG_EDITABLE
                .iter()
                .any(|(key, _)| e.key.eq_ignore_ascii_case(key))),
            "a non-editable key crossed IPC: {entries:?}"
        );
        assert!(entries.iter().any(|e| {
            e.scope == crate::engine::git_reader::ConfigScope::Local
                && e.key == "user.name"
                && e.value == "Ada Lovelace"
        }));
    }

    /// Every value the panel can write keeps an inert repository inert, with
    /// two exceptions, both stricter: after them the next admission asks a
    /// person instead of admitting the repository as inert. `rerere.enabled`
    /// names no program but is not on the inert allowlist, and
    /// `waylode.provenanceNotesSync` turned on sends notes to a remote.
    #[cfg(unix)]
    #[test]
    fn every_editable_repo_config_value_names_no_program() {
        for (key, values) in GitWriter::REPO_CONFIG_EDITABLE {
            if *key == "rerere.enabled" {
                continue;
            }
            let (section, name) = key.split_once('.').expect("section.key");
            let samples: Vec<&str> = match values {
                Some(values) => values.to_vec(),
                None => vec!["Ada Lovelace", "ada@example.org"],
            };
            for value in samples {
                let judged =
                    crate::repository_trust::inert_config_allowed(section, None, name, Some(value));
                if *key == PROVENANCE_NOTES_SYNC_CONFIG_KEY && value == "true" {
                    let why = judged
                        .expect_err("sharing notes asks a person first")
                        .to_string();
                    assert!(why.contains("sends notes"), "{why}");
                    continue;
                }
                judged.unwrap_or_else(|e| panic!("{key}={value} is not inert: {e}"));
            }
        }
    }

    #[test]
    fn git_exclude_reads_writes_worktrees_and_enforces_safety_caps() {
        use crate::procguard::LockedSpawn;
        let dir = init_config_test_repo();
        let path = dir.path().to_str().unwrap();

        // Missing info/exclude (and missing info/ dir) reads as empty string and creates info/ on save.
        let info_dir = dir.path().join(".git").join("info");
        let _ = std::fs::remove_dir_all(&info_dir);
        assert_eq!(GitWriter::read_git_exclude(path).unwrap(), "");

        GitWriter::write_git_exclude(path, "*.local\n.env.secret\n").unwrap();
        assert_eq!(
            GitWriter::read_git_exclude(path).unwrap(),
            "*.local\n.env.secret\n"
        );

        // Linked worktree shares $GIT_COMMON_DIR/info/exclude.
        let host = tempfile::TempDir::new().unwrap();
        let linked = host.path().join("linked-wt");
        let out = std::process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "wt-branch",
                linked.to_str().unwrap(),
            ])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        crate::test_support::trust_repo(&linked);
        let linked_path = linked.to_str().unwrap();

        assert_eq!(
            GitWriter::read_git_exclude(linked_path).unwrap(),
            "*.local\n.env.secret\n"
        );
        GitWriter::write_git_exclude(linked_path, "*.local\nfrom-worktree/\n").unwrap();
        assert_eq!(
            GitWriter::read_git_exclude(path).unwrap(),
            "*.local\nfrom-worktree/\n"
        );

        // Non-UTF-8 content is refused without truncating user data.
        let exclude_file = info_dir.join("exclude");
        let invalid_bytes = vec![0xff, 0xfe, b'\n'];
        std::fs::write(&exclude_file, &invalid_bytes).unwrap();
        let utf8_err = GitWriter::read_git_exclude(path).expect_err("non-UTF-8 must fail");
        assert!(utf8_err.message().contains("UTF-8"), "{utf8_err:?}");
        assert_eq!(std::fs::read(&exclude_file).unwrap(), invalid_bytes);

        // Over 1 MiB file is refused without truncating user data.
        let oversized = vec![b'a'; GitWriter::GIT_EXCLUDE_CAP + 1];
        std::fs::write(&exclude_file, &oversized).unwrap();
        let cap_err = GitWriter::read_git_exclude(path).expect_err("oversized exclude must fail");
        assert!(cap_err.message().contains("limit"), "{cap_err:?}");
        assert_eq!(
            std::fs::read(&exclude_file).unwrap().len(),
            GitWriter::GIT_EXCLUDE_CAP + 1
        );

        let write_cap_err =
            GitWriter::write_git_exclude(path, &"x".repeat(GitWriter::GIT_EXCLUDE_CAP + 1))
                .expect_err("oversized write must fail");
        assert!(
            write_cap_err.message().contains("limit"),
            "{write_cap_err:?}"
        );

        // Clean up linked worktree.
        let _ = std::process::Command::new("git")
            .args(["worktree", "remove", "--force", linked.to_str().unwrap()])
            .current_dir(dir.path())
            .output_locked();
    }

    #[test]
    fn repo_config_and_exclude_reads_start_at_most_one_git_process() {
        use crate::procguard::LockedSpawn;
        let dir = init_config_test_repo();
        let path = dir.path().to_str().unwrap();
        GitWriter::set_repo_config_value(path, "pull.rebase", "true").unwrap();
        GitWriter::write_git_exclude(path, "*.tmp\n.env.local\n").unwrap();

        let host = tempfile::TempDir::new().unwrap();
        let linked = host.path().join("reads-wt");
        let out = std::process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "reads-branch",
                linked.to_str().unwrap(),
            ])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert!(out.status.success());
        crate::test_support::trust_repo(&linked);
        let linked_path = linked.to_str().unwrap();

        // The settings panel reads both on every open: the config costs one git process
        // and the exclude file none, however slow this machine is to start one.
        for repo in [path, linked_path] {
            let spawned_by = |read: &dyn Fn()| {
                let cwd = Path::new(repo).canonicalize().unwrap();
                let before = crate::engine::process::spawn_log::spawns_in(&cwd).len();
                read();
                crate::engine::process::spawn_log::spawns_in(&cwd).split_off(before)
            };
            for _ in 0..3 {
                let config = spawned_by(&|| {
                    GitWriter::list_repo_config(repo).unwrap();
                });
                assert_eq!(config.len(), 1, "{repo}: {config:?}");
                assert!(config[0].iter().any(|arg| arg == "config"), "{config:?}");
                let exclude = spawned_by(&|| {
                    GitWriter::read_git_exclude(repo).unwrap();
                });
                assert!(exclude.is_empty(), "{repo}: {exclude:?}");
            }
        }

        let _ = std::process::Command::new("git")
            .args(["worktree", "remove", "--force", linked.to_str().unwrap()])
            .current_dir(dir.path())
            .output_locked();
    }

    #[test]
    fn force_move_and_orphan_argv_validate_inputs_and_reject_flag_injection() {
        assert_eq!(
            GitWriter::force_move_branch_argv("feat/topic", "HEAD~1").unwrap(),
            vec!["git", "branch", "-f", "feat/topic", "HEAD~1"]
        );
        assert_eq!(
            GitWriter::create_orphan_branch_argv("gh-pages").unwrap(),
            vec!["git", "switch", "--orphan", "gh-pages"]
        );

        for bad_branch in [
            "",
            "-f",
            "--orphan",
            "refs/heads/main",
            "bad..name",
            "bad name",
        ] {
            assert!(
                GitWriter::force_move_branch_argv(bad_branch, "HEAD").is_err(),
                "force_move_branch_argv must reject branch '{bad_branch}'"
            );
            assert!(
                GitWriter::create_orphan_branch_argv(bad_branch).is_err(),
                "create_orphan_branch_argv must reject branch '{bad_branch}'"
            );
        }

        for bad_target in ["", "-f", "--delete", "HEAD@{1}", "a..b", "HEAD^{tree}"] {
            assert!(
                GitWriter::force_move_branch_argv("feat/topic", bad_target).is_err(),
                "force_move_branch_argv must reject target '{bad_target}'"
            );
        }
    }

    #[test]
    fn set_upstream_argv_takes_only_a_full_remote_ref() {
        assert_eq!(
            GitWriter::set_upstream_argv("feat/x", Some("refs/remotes/origin/feat/x")).unwrap(),
            vec![
                "git",
                "branch",
                "--set-upstream-to=refs/remotes/origin/feat/x",
                "feat/x"
            ]
        );
        assert_eq!(
            GitWriter::set_upstream_argv("feat/x", None).unwrap(),
            vec!["git", "branch", "--unset-upstream", "feat/x"]
        );
        for bad in [
            "",
            "origin/feat/x",
            "refs/heads/main",
            "refs/remotes/",
            "refs/remotes/bad..name",
        ] {
            assert!(
                GitWriter::set_upstream_argv("feat/x", Some(bad)).is_err(),
                "upstream '{bad}' must be refused"
            );
        }
        for bad in ["", "-D", "refs/heads/main"] {
            assert!(GitWriter::set_upstream_argv(bad, None).is_err());
        }
    }

    /// A local branch literally named `origin/feat` must not be picked over the
    /// remote-tracking branch of that name.
    #[test]
    fn set_upstream_tracks_the_remote_branch_and_unsets_it_again() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        git_text(repo, &["remote", "add", "origin", "/nonexistent"]).unwrap();
        git_text(repo, &["update-ref", "refs/remotes/origin/feat", "HEAD"]).unwrap();
        git_text(repo, &["branch", "origin/feat"]).unwrap();
        git_text(repo, &["branch", "topic"]).unwrap();
        let tracked = || {
            git_text(
                repo,
                &["for-each-ref", "--format=%(upstream)", "refs/heads/topic"],
            )
            .unwrap()
            .trim()
            .to_string()
        };

        GitWriter::set_upstream(repo_str, "topic", Some("refs/remotes/origin/feat")).unwrap();
        assert_eq!(tracked(), "refs/remotes/origin/feat");
        GitWriter::set_upstream(repo_str, "topic", None).unwrap();
        assert_eq!(tracked(), "");
        GitWriter::set_upstream(repo_str, "topic", Some("refs/remotes/origin/absent"))
            .expect_err("a remote branch nobody fetched cannot be tracked");
        assert_eq!(tracked(), "");
    }

    fn init_branch_test_repo() -> tempfile::TempDir {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path();
        let status = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(repo)
            .status_locked()
            .unwrap();
        assert!(status.success(), "git init failed");
        crate::test_support::trust_repo(repo);
        git_text(repo, &["config", "user.name", "Test User"]).unwrap();
        git_text(repo, &["config", "user.email", "test@example.com"]).unwrap();
        git_text(repo, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git_text(repo, &["add", "README.md"]).unwrap();
        git_text(repo, &["commit", "-m", "initial"]).unwrap();
        dir
    }

    #[test]
    fn force_move_branch_moves_ref_records_op_snapshot_clears_stack_and_returns_old_tip() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();

        let first_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(repo.join("second.txt"), "two\n").unwrap();
        git_text(repo, &["add", "second.txt"]).unwrap();
        git_text(repo, &["commit", "-m", "second"]).unwrap();
        let second_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        GitWriter::create_branch(repo_str, "feat/move-me", Some(&second_sha)).unwrap();
        GitWriter::set_stack_parent(repo, "feat/move-me", "main", Some(&first_sha)).unwrap();

        let before_ops = git_text(
            repo,
            &["for-each-ref", "--format=%(refname)", "refs/gitpulse/ops"],
        )
        .unwrap()
        .lines()
        .count();

        let prev_tip = GitWriter::force_move_branch(repo_str, "feat/move-me", &first_sha).unwrap();
        assert_eq!(prev_tip, second_sha);

        let new_tip = git_text(repo, &["rev-parse", "refs/heads/feat/move-me"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(new_tip, first_sha);

        let after_ops = git_text(
            repo,
            &["for-each-ref", "--format=%(refname)", "refs/gitpulse/ops"],
        )
        .unwrap()
        .lines()
        .count();
        assert!(
            after_ops > before_ops,
            "force_move_branch must record a pre-op undo snapshot"
        );
        assert!(
            !GitWriter::read_stack_metadata(repo)
                .unwrap()
                .contains_key("feat/move-me"),
            "force_move_branch must clear stale stack metadata"
        );
    }

    #[test]
    fn force_move_branch_refuses_locked_in_and_protected_branches_before_snapshotting() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        let first_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(repo.join("second.txt"), "two\n").unwrap();
        git_text(repo, &["add", "second.txt"]).unwrap();
        git_text(repo, &["commit", "-m", "second"]).unwrap();
        let second_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        // Park HEAD elsewhere so `main` is checked out nowhere and only the
        // protection can refuse it.
        git_text(repo, &["switch", "-c", "work"]).unwrap();
        for name in ["kept/topic", "archive/old", "develop"] {
            GitWriter::create_branch(repo_str, name, Some(&second_sha)).unwrap();
        }
        git_text(
            repo,
            &[
                "config",
                "--local",
                "--add",
                crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY,
                "kept",
            ],
        )
        .unwrap();
        let ops = || {
            git_text(
                repo,
                &["for-each-ref", "--format=%(refname)", "refs/gitpulse/ops"],
            )
            .unwrap()
            .lines()
            .count()
        };
        let before_ops = ops();

        for branch in ["kept/topic", "archive/old", "main", "develop"] {
            let err = GitWriter::force_move_branch(repo_str, branch, &first_sha)
                .expect_err("a protected or locked-in branch must be refused");
            assert!(
                err.message().contains("Cannot force-move"),
                "{branch}: {err:?}"
            );
            let tip = git_text(repo, &["rev-parse", &format!("refs/heads/{branch}")])
                .unwrap()
                .trim()
                .to_string();
            assert_eq!(tip, second_sha, "{branch} was moved");
        }
        assert_eq!(
            ops(),
            before_ops,
            "a refused move must not record an undo entry"
        );

        // An ordinary branch still moves.
        GitWriter::create_branch(repo_str, "feat/free", Some(&second_sha)).unwrap();
        GitWriter::force_move_branch(repo_str, "feat/free", &first_sha).unwrap();
    }

    #[test]
    fn force_move_branch_refuses_ci_toml_land_queue_protected_branches_and_fails_closed() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        crate::test_support::trust_repo(repo);

        let first_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(repo.join("second.txt"), "two\n").unwrap();
        git_text(repo, &["add", "second.txt"]).unwrap();
        git_text(repo, &["commit", "-m", "second"]).unwrap();
        let second_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_text(repo, &["switch", "-c", "work"]).unwrap();

        for name in ["release/2.0", "qa", "feat/free"] {
            GitWriter::create_branch(repo_str, name, Some(&second_sha)).unwrap();
        }
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            r#"
[land_queue]
protected_branches = ["release/*"]

[land_queue.branches]
qa = "require_full_suite"
"#,
        )
        .unwrap();

        let ops = || {
            git_text(
                repo,
                &["for-each-ref", "--format=%(refname)", "refs/gitpulse/ops"],
            )
            .unwrap()
            .lines()
            .count()
        };
        let before_ops = ops();

        // 1. Branches matching [land_queue].protected_branches or [land_queue.branches]
        //    are refused before snapshotting.
        for branch in ["release/2.0", "qa"] {
            let err = GitWriter::force_move_branch(repo_str, branch, &first_sha)
                .expect_err("ci.toml [land_queue] protected branch must be refused");
            assert!(
                err.message().contains("Cannot force-move")
                    && err.message().contains(".waylode/ci.toml"),
                "{branch}: {err:?}"
            );
            let tip = git_text(repo, &["rev-parse", &format!("refs/heads/{branch}")])
                .unwrap()
                .trim()
                .to_string();
            assert_eq!(tip, second_sha, "{branch} was moved");
        }
        assert_eq!(
            ops(),
            before_ops,
            "refused ci.toml protected move must not record an undo entry"
        );

        // 2. Malformed .waylode/ci.toml fails closed even for an ordinary branch.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nunknown_key = \"bad\"\n",
        )
        .unwrap();
        let err = GitWriter::force_move_branch(repo_str, "feat/free", &first_sha)
            .expect_err("malformed .waylode/ci.toml must fail closed");
        assert!(
            err.message().contains("failing closed"),
            "expected fail-closed error, got {err:?}"
        );
        assert_eq!(
            git_text(repo, &["rev-parse", "refs/heads/feat/free"])
                .unwrap()
                .trim(),
            second_sha
        );
        assert_eq!(ops(), before_ops);

        // 3. Untrusted repo with .waylode/ci.toml also fails closed before snapshotting.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        crate::repository_trust::revoke(repo_str).expect("revoke trust");
        assert!(
            crate::engine::land_queue::ci_toml_protected_branch_reason(repo, "feat/free").is_err(),
            "ci_toml_protected_branch_reason must fail closed on untrusted repo"
        );
        let err = GitWriter::force_move_branch(repo_str, "feat/free", &first_sha)
            .expect_err("untrusted repo with .waylode/ci.toml must be refused");
        assert!(
            err.message().contains("REPOSITORY_TRUST_REQUIRED")
                || err.message().contains("failing closed"),
            "expected trust or fail-closed error, got {err:?}"
        );
        crate::test_support::trust_repo(repo);
        assert_eq!(
            git_text(repo, &["rev-parse", "refs/heads/feat/free"])
                .unwrap()
                .trim(),
            second_sha
        );
        assert_eq!(ops(), before_ops);

        // 4. Once trusted again, an unprotected branch moves normally.
        GitWriter::force_move_branch(repo_str, "feat/free", &first_sha).unwrap();
        assert_eq!(
            git_text(repo, &["rev-parse", "refs/heads/feat/free"])
                .unwrap()
                .trim(),
            first_sha
        );
    }

    #[test]
    fn delete_and_rename_branch_enforce_ci_toml_and_locked_in_protection_fail_closed() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();

        git_text(repo, &["branch", "release/2.0"]).unwrap();
        git_text(repo, &["branch", "keep/locked"]).unwrap();
        git_text(repo, &["branch", "feat/disposable"]).unwrap();
        git_text(
            repo,
            &[
                "config",
                "--local",
                "--add",
                crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY,
                "keep/locked",
            ],
        )
        .unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();

        // 1. Protected `.waylode/ci.toml` branch cannot be deleted (force or safe) or renamed.
        for force in [false, true] {
            let err = GitWriter::delete_branch(repo_str, "release/2.0", force)
                .expect_err("ci.toml protected branch delete must be refused");
            assert!(
                err.message().contains(".waylode/ci.toml"),
                "expected ci.toml reason, got {err:?}"
            );
        }
        let err = GitWriter::rename_branch(repo_str, "release/2.0", "release/old")
            .expect_err("ci.toml protected branch rename must be refused");
        assert!(
            err.message().contains(".waylode/ci.toml"),
            "expected ci.toml reason, got {err:?}"
        );

        // 2. Locked-in branch cannot be deleted or renamed.
        let err = GitWriter::delete_branch(repo_str, "keep/locked", true)
            .expect_err("locked-in branch delete must be refused");
        assert!(err.message().contains("locked-in"), "{err:?}");
        let err = GitWriter::rename_branch(repo_str, "keep/locked", "keep/other")
            .expect_err("locked-in branch rename must be refused");
        assert!(err.message().contains("locked-in"), "{err:?}");

        // 3. Invalid `.waylode/ci.toml` fails closed even for an ordinary branch.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nunknown_key = \"bad\"\n",
        )
        .unwrap();
        let err = GitWriter::delete_branch(repo_str, "feat/disposable", false)
            .expect_err("malformed ci.toml must fail closed on delete");
        assert!(err.message().contains("failing closed"), "{err:?}");
        let err = GitWriter::rename_branch(repo_str, "feat/disposable", "feat/renamed")
            .expect_err("malformed ci.toml must fail closed on rename");
        assert!(err.message().contains("failing closed"), "{err:?}");

        // 4. Valid `.waylode/ci.toml` allows renaming and deleting unprotected branches.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        GitWriter::rename_branch(repo_str, "feat/disposable", "feat/renamed").unwrap();
        GitWriter::delete_branch(repo_str, "feat/renamed", false).unwrap();
    }

    #[test]
    fn force_move_branch_refuses_branch_checked_out_in_main_or_linked_worktree() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        let head_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let current = crate::engine::git_reader::head_branch(repo)
            .unwrap()
            .expect("initial branch");

        let err = GitWriter::force_move_branch(repo_str, &current, &head_sha)
            .expect_err("checked-out main branch must be refused");
        assert!(
            err.message().contains("Reset Branch Here"),
            "error should direct user to Reset Branch Here: {err:?}"
        );

        // Linked worktree checkout must also be refused.
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_path = wt_parent.path().join("wt-linked");
        git_text(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/linked",
                wt_path.to_str().unwrap(),
            ],
        )
        .unwrap();

        let wt_err = GitWriter::force_move_branch(repo_str, "feat/linked", &head_sha)
            .expect_err("branch checked out in linked worktree must be refused");
        assert!(
            wt_err.message().contains("Reset Branch Here"),
            "linked worktree error should direct user to Reset Branch Here: {wt_err:?}"
        );
    }

    #[test]
    fn create_orphan_branch_creates_unborn_head_with_zero_parents_and_respects_dirty_worktree() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        let original_branch = crate::engine::git_reader::head_branch(repo)
            .unwrap()
            .expect("initial branch");

        // Dirty tracked change conflicts with `git switch --orphan` and must leave HEAD unchanged.
        std::fs::write(repo.join("README.md"), "dirty-uncommitted\n").unwrap();
        let dirty_err = GitWriter::create_orphan_branch(repo_str, "orphan/dirty");
        assert!(
            dirty_err.is_err(),
            "dirty tracked file should fail orphan switch"
        );
        assert_eq!(
            crate::engine::git_reader::head_branch(repo)
                .unwrap()
                .as_deref(),
            Some(original_branch.as_str())
        );

        // Clean working tree succeeds and yields an unborn HEAD with zero parents on first commit.
        git_text(repo, &["checkout", "--", "README.md"]).unwrap();
        let outcome = GitWriter::create_orphan_branch(repo_str, "orphan/docs").unwrap();
        assert!(!outcome.detached);
        assert_eq!(
            crate::engine::git_reader::head_branch(repo)
                .unwrap()
                .as_deref(),
            Some("orphan/docs")
        );
        assert!(
            git_text(repo, &["rev-parse", "--verify", "HEAD"]).is_err(),
            "orphan branch HEAD must be unborn before first commit"
        );

        std::fs::write(repo.join("orphan.txt"), "root\n").unwrap();
        git_text(repo, &["add", "orphan.txt"]).unwrap();
        git_text(repo, &["commit", "-m", "orphan root"]).unwrap();
        let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            1,
            "orphan root commit must have zero parents: {parents}"
        );
    }

    #[test]
    #[ignore = "bounds real git spawns on a wall clock; host load decides it; run with --ignored --nocapture"]
    fn force_move_and_orphan_branch_median_latency_under_150ms() {
        let dir = init_branch_test_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();

        let first_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git_text(repo, &["add", "b.txt"]).unwrap();
        git_text(repo, &["commit", "-m", "second"]).unwrap();
        let second_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let main_branch = crate::engine::git_reader::head_branch(repo)
            .unwrap()
            .expect("main branch");

        GitWriter::create_branch(repo_str, "bench/move", Some(&first_sha)).unwrap();

        let mut move_samples_ms = Vec::with_capacity(10);
        for i in 0..10 {
            let target = if i % 2 == 0 { &second_sha } else { &first_sha };
            let start = std::time::Instant::now();
            GitWriter::force_move_branch(repo_str, "bench/move", target).unwrap();
            move_samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        let mut move_measured = move_samples_ms[1..].to_vec();
        move_measured.sort_by(|a, b| a.total_cmp(b));
        let move_median = move_measured[move_measured.len() / 2];

        let mut orphan_samples_ms = Vec::with_capacity(10);
        for i in 0..10 {
            let name = format!("bench/orphan-{i}");
            let start = std::time::Instant::now();
            GitWriter::create_orphan_branch(repo_str, &name).unwrap();
            orphan_samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            git_text(repo, &["switch", &main_branch]).unwrap();
        }
        let mut orphan_measured = orphan_samples_ms[1..].to_vec();
        orphan_measured.sort_by(|a, b| a.total_cmp(b));
        let orphan_median = orphan_measured[orphan_measured.len() / 2];

        eprintln!(
            "TIMING: force_move_branch median={move_median:.2}ms (9 measured runs after 1 warmup), create_orphan_branch median={orphan_median:.2}ms (9 measured runs after 1 warmup)"
        );

        assert!(
            move_median < 150.0,
            "force_move_branch median {move_median:.2}ms exceeded 150ms (samples: {move_measured:?})"
        );
        assert!(
            orphan_median < 150.0,
            "create_orphan_branch median {orphan_median:.2}ms exceeded 150ms (samples: {orphan_measured:?})"
        );
    }

    #[test]
    fn commit_note_round_trip_overwrite_and_empty_removal() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let repo_str = dir.path().to_str().unwrap();
        let head = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Initially no note.
        let initial = crate::engine::git_reader::GitReader::get_commit_notes(
            repo_str,
            std::slice::from_ref(&head),
        )
        .unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].note, None);

        // Add multi-line note via stdin and read back through GitReader.
        let multi = "Reviewed by Ana\nSecond line with --flags and 'quotes'";
        GitWriter::set_commit_note(repo_str, &head, multi).unwrap();
        let added = crate::engine::git_reader::GitReader::get_commit_notes(
            repo_str,
            std::slice::from_ref(&head),
        )
        .unwrap();
        assert_eq!(added[0].note.as_deref().map(str::trim_end), Some(multi));

        // Overwrite existing note.
        GitWriter::set_commit_note(repo_str, &head, "Updated note text").unwrap();
        let updated = crate::engine::git_reader::GitReader::get_commit_notes(
            repo_str,
            std::slice::from_ref(&head),
        )
        .unwrap();
        assert_eq!(
            updated[0].note.as_deref().map(str::trim_end),
            Some("Updated note text")
        );

        // Whitespace-only input removes the note rather than storing blanks.
        GitWriter::set_commit_note(repo_str, &head, "   \n\t  ").unwrap();
        let after_ws = crate::engine::git_reader::GitReader::get_commit_notes(
            repo_str,
            std::slice::from_ref(&head),
        )
        .unwrap();
        assert_eq!(after_ws[0].note, None);

        // Empty string and explicit remove on missing note are idempotent.
        GitWriter::set_commit_note(repo_str, &head, "").unwrap();
        GitWriter::remove_commit_note(repo_str, &head).unwrap();

        // Explicit remove deletes an existing note.
        GitWriter::set_commit_note(repo_str, &head, "Temporary note").unwrap();
        GitWriter::remove_commit_note(repo_str, &head).unwrap();
        let after_remove = crate::engine::git_reader::GitReader::get_commit_notes(
            repo_str,
            std::slice::from_ref(&head),
        )
        .unwrap();
        assert_eq!(after_remove[0].note, None);
    }

    #[test]
    fn commit_note_rejects_invalid_and_option_like_oids() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let repo_str = dir.path().to_str().unwrap();

        for bad in ["", "HEAD", "--ref=refs/notes/evil", "-f", "not-hex!"] {
            assert!(
                GitWriter::set_commit_note(repo_str, bad, "hello").is_err(),
                "set_commit_note should reject invalid oid {bad:?}"
            );
            assert!(
                GitWriter::remove_commit_note(repo_str, bad).is_err(),
                "remove_commit_note should reject invalid oid {bad:?}"
            );
        }
    }

    #[test]
    fn commit_note_is_isolated_from_gitpulse_session_provenance_notes() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap();
        let head = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Seed an internal provenance note under refs/notes/gitpulse/sessions.
        let session_payload = r#"{"session_id":"sess-1","summary":"agent run"}"#;
        let seeded = git_captured_with_stdin(
            repo,
            &[
                "notes",
                "--ref",
                crate::engine::provenance::SESSION_NOTES_REF,
                "add",
                "-f",
                "-F",
                "-",
                &head,
            ],
            session_payload.as_bytes(),
        )
        .unwrap();
        assert!(seeded.success, "seeding session provenance note failed");

        // Write, overwrite, and remove plain commit notes.
        GitWriter::set_commit_note(repo_str, &head, "Plain user note").unwrap();
        GitWriter::set_commit_note(repo_str, &head, "Updated plain note").unwrap();
        GitWriter::remove_commit_note(repo_str, &head).unwrap();

        // Internal provenance note must remain intact.
        let prov = git_text(
            repo,
            &[
                "notes",
                "--ref",
                crate::engine::provenance::SESSION_NOTES_REF,
                "show",
                &head,
            ],
        )
        .unwrap();
        assert_eq!(prov.trim(), session_payload);
    }

    #[test]
    fn commit_note_operations_latency_measurement() {
        let dir = init_repo_with_commit();
        configure_identity(dir.path());
        let repo_str = dir.path().to_str().unwrap();
        let head = git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let mut add_ms = Vec::with_capacity(10);
        let mut edit_ms = Vec::with_capacity(10);
        let mut remove_ms = Vec::with_capacity(10);

        for i in 0..10 {
            let t0 = std::time::Instant::now();
            GitWriter::set_commit_note(repo_str, &head, &format!("Add note iteration {i}"))
                .unwrap();
            add_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = std::time::Instant::now();
            GitWriter::set_commit_note(
                repo_str,
                &head,
                &format!("Edited note iteration {i}\nline two"),
            )
            .unwrap();
            edit_ms.push(t1.elapsed().as_secs_f64() * 1000.0);

            let t2 = std::time::Instant::now();
            GitWriter::remove_commit_note(repo_str, &head).unwrap();
            remove_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
        }

        let stats = |mut samples: Vec<f64>| -> (f64, f64) {
            samples.sort_by(|a, b| a.total_cmp(b));
            let median = samples[samples.len() / 2];
            let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
            (median, p95)
        };
        let (add_med, add_p95) = stats(add_ms);
        let (edit_med, edit_p95) = stats(edit_ms);
        let (rm_med, rm_p95) = stats(remove_ms);

        eprintln!(
            "TIMING: commit_note (10 runs) add median={add_med:.2}ms p95={add_p95:.2}ms | edit median={edit_med:.2}ms p95={edit_p95:.2}ms | remove median={rm_med:.2}ms p95={rm_p95:.2}ms"
        );
    }

    fn read_zip_entries(bytes: &[u8]) -> Vec<String> {
        let eocd_pos = bytes
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .expect("valid zip EOCD");
        let cd_size =
            u32::from_le_bytes(bytes[eocd_pos + 12..eocd_pos + 16].try_into().unwrap()) as usize;
        let cd_offset =
            u32::from_le_bytes(bytes[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
        let cd = &bytes[cd_offset..cd_offset + cd_size];
        let mut entries = Vec::new();
        let mut pos = 0;
        while pos + 46 <= cd.len() && &cd[pos..pos + 4] == b"PK\x01\x02" {
            let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
            let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
            let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
            let name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).into_owned();
            entries.push(name);
            pos += 46 + name_len + extra_len + comment_len;
        }
        entries
    }

    fn read_tar_gz_entries(bytes: &[u8]) -> Vec<String> {
        use std::io::Read as _;
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        let mut tar = Vec::new();
        decoder.read_to_end(&mut tar).expect("valid gzip stream");
        let mut entries = Vec::new();
        let mut pos = 0;
        while pos + 512 <= tar.len() {
            let header = &tar[pos..pos + 512];
            if header.iter().all(|&b| b == 0) {
                break;
            }
            let raw_name = &header[..100];
            let name_end = raw_name.iter().position(|&b| b == 0).unwrap_or(100);
            let name = String::from_utf8_lossy(&raw_name[..name_end]);
            let raw_prefix = &header[345..500];
            let prefix_end = raw_prefix.iter().position(|&b| b == 0).unwrap_or(155);
            let prefix = String::from_utf8_lossy(&raw_prefix[..prefix_end]);
            let full_name = if prefix.is_empty() {
                name.into_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let typeflag = header[156];
            // Skip PAX extended header pseudo-entries ('x' / 'g').
            if typeflag != b'x' && typeflag != b'g' && !full_name.is_empty() {
                entries.push(full_name);
            }
            let size_field = &header[124..136];
            let size_str = String::from_utf8_lossy(size_field)
                .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
                .to_owned();
            let size = usize::from_str_radix(&size_str, 8).unwrap_or(0);
            pos += 512 + size.div_ceil(512) * 512;
        }
        entries
    }

    fn archive_git_ok(dir: &std::path::Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(args)
            .current_dir(dir)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {}: {err}", args.join(" ")));
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn setup_archive_test_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        archive_git_ok(dir.path(), &["init", "-q", "-b", "main"]);
        archive_git_ok(dir.path(), &["config", "user.name", "Archive Tester"]);
        archive_git_ok(dir.path(), &["config", "user.email", "archive@example.com"]);
        archive_git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("README.md"), "# Hello\n").unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(
            dir.path().join("secret.local"),
            "ignored by export-ignore\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".gitattributes"),
            "secret.local export-ignore\n",
        )
        .unwrap();
        archive_git_ok(dir.path(), &["add", "."]);
        archive_git_ok(dir.path(), &["commit", "-q", "-m", "initial commit"]);
        crate::test_support::trust_repo(dir.path());
        dir
    }

    #[test]
    fn export_archive_zip_and_tar_gz_include_prefix_and_honor_export_ignore() {
        let repo = setup_archive_test_repo();
        let repo_str = repo.path().to_str().unwrap();
        let out_dir = tempfile::TempDir::new().unwrap();

        let zip_path = out_dir.path().join("my-repo-main.zip");
        GitWriter::export_archive(
            repo_str,
            "HEAD",
            &zip_path,
            ArchiveFormat::Zip,
            "feat/login",
        )
        .expect("zip archive should succeed");
        let zip_entries = read_zip_entries(&std::fs::read(&zip_path).unwrap());
        assert!(
            zip_entries.iter().any(|e| e == "feat-login/README.md"),
            "zip missing prefixed README.md: {zip_entries:?}"
        );
        assert!(
            zip_entries.iter().any(|e| e == "feat-login/src/main.rs"),
            "zip missing prefixed src/main.rs: {zip_entries:?}"
        );
        assert!(
            !zip_entries.iter().any(|e| e.contains("secret.local")),
            "zip must exclude export-ignore file: {zip_entries:?}"
        );

        let tar_path = out_dir.path().join("my-repo-main.tar.gz");
        GitWriter::export_archive(
            repo_str,
            "main",
            &tar_path,
            ArchiveFormat::TarGz,
            "release/v1.0",
        )
        .expect("tar.gz archive should succeed");
        let tar_entries = read_tar_gz_entries(&std::fs::read(&tar_path).unwrap());
        assert!(
            tar_entries.iter().any(|e| e == "release-v1.0/README.md"),
            "tar.gz missing prefixed README.md: {tar_entries:?}"
        );
        assert!(
            tar_entries.iter().any(|e| e == "release-v1.0/src/main.rs"),
            "tar.gz missing prefixed src/main.rs: {tar_entries:?}"
        );
        assert!(
            !tar_entries.iter().any(|e| e.contains("secret.local")),
            "tar.gz must exclude export-ignore file: {tar_entries:?}"
        );

        // No leftover temporary files in output directory.
        let leftover: Vec<_> = std::fs::read_dir(out_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");
    }

    #[test]
    fn export_archive_rejects_invalid_revision_and_cleans_up_temp_file() {
        let repo = setup_archive_test_repo();
        let repo_str = repo.path().to_str().unwrap();
        let out_dir = tempfile::TempDir::new().unwrap();
        let zip_path = out_dir.path().join("bad.zip");

        assert!(
            GitWriter::export_archive(repo_str, "-evil", &zip_path, ArchiveFormat::Zip, "bad")
                .is_err()
        );
        assert!(GitWriter::export_archive(
            repo_str,
            "HEAD~1..HEAD",
            &zip_path,
            ArchiveFormat::Zip,
            "bad"
        )
        .is_err());
        assert!(GitWriter::export_archive(
            repo_str,
            "refs/heads/does-not-exist",
            &zip_path,
            ArchiveFormat::Zip,
            "bad"
        )
        .is_err());

        assert!(!zip_path.exists());
        let entries: Vec<_> = std::fs::read_dir(out_dir.path()).unwrap().collect();
        assert!(
            entries.is_empty(),
            "no partial or temp files should remain after error"
        );
    }

    #[test]
    fn export_archive_rejects_empty_repo_and_directory_target() {
        // Empty repo (no commits yet)
        let empty_repo = tempfile::TempDir::new().unwrap();
        archive_git_ok(empty_repo.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(empty_repo.path());
        let out_dir = tempfile::TempDir::new().unwrap();
        let out_file = out_dir.path().join("empty.zip");
        assert!(GitWriter::export_archive(
            empty_repo.path().to_str().unwrap(),
            "HEAD",
            &out_file,
            ArchiveFormat::Zip,
            "empty"
        )
        .is_err());
        assert!(!out_file.exists());
        assert_eq!(std::fs::read_dir(out_dir.path()).unwrap().count(), 0);

        // Directory target
        let repo = setup_archive_test_repo();
        let dir_target = out_dir.path().join("already-a-folder.zip");
        std::fs::create_dir(&dir_target).unwrap();
        let err = GitWriter::export_archive(
            repo.path().to_str().unwrap(),
            "HEAD",
            &dir_target,
            ArchiveFormat::Zip,
            "repo",
        )
        .expect_err("directory target must be rejected");
        assert!(
            err.message().contains("already-a-folder.zip"),
            "unexpected error: {}",
            err.message()
        );
        assert!(dir_target.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn export_archive_rejects_read_only_destination_folder() {
        use std::os::unix::fs::PermissionsExt;
        let repo = setup_archive_test_repo();
        let out_dir = tempfile::TempDir::new().unwrap();
        let locked = out_dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let target = locked.join("archive.zip");
        let result = GitWriter::export_archive(
            repo.path().to_str().unwrap(),
            "HEAD",
            &target,
            ArchiveFormat::Zip,
            "repo",
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if let Err(err) = result {
            assert!(!err.message().is_empty());
            assert!(!target.exists());
        }
    }

    #[test]
    fn sanitize_archive_prefix_strips_separators_controls_and_leading_dots() {
        assert_eq!(sanitize_archive_prefix("feat/login"), "feat-login");
        assert_eq!(
            sanitize_archive_prefix("../../etc/passwd"),
            "-..-etc-passwd"
        );
        assert_eq!(sanitize_archive_prefix(".hidden"), "hidden");
        assert_eq!(sanitize_archive_prefix("line\nbreak\0ok"), "line break ok");
        assert_eq!(sanitize_archive_prefix("   ...  "), "archive");
    }

    #[test]
    fn export_archive_repeated_run_latency_stays_within_budget() {
        let repo = setup_archive_test_repo();
        let repo_str = repo.path().to_str().unwrap();
        let out_dir = tempfile::TempDir::new().unwrap();

        let mut zip_samples_ms = Vec::with_capacity(6);
        for i in 0..6 {
            let out_path = out_dir.path().join(format!("bench-zip-{i}.zip"));
            let t0 = Instant::now();
            GitWriter::export_archive(repo_str, "HEAD", &out_path, ArchiveFormat::Zip, "bench")
                .expect("zip export");
            zip_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let mut zip_measured = zip_samples_ms[1..].to_vec();
        zip_measured.sort_by(|a, b| a.total_cmp(b));
        let zip_median = zip_measured[zip_measured.len() / 2];
        let zip_min = zip_measured[0];
        let zip_max = *zip_measured.last().unwrap();

        let mut tar_samples_ms = Vec::with_capacity(6);
        for i in 0..6 {
            let out_path = out_dir.path().join(format!("bench-tar-{i}.tar.gz"));
            let t0 = Instant::now();
            GitWriter::export_archive(repo_str, "HEAD", &out_path, ArchiveFormat::TarGz, "bench")
                .expect("tar.gz export");
            tar_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let mut tar_measured = tar_samples_ms[1..].to_vec();
        tar_measured.sort_by(|a, b| a.total_cmp(b));
        let tar_median = tar_measured[tar_measured.len() / 2];
        let tar_min = tar_measured[0];
        let tar_max = *tar_measured.last().unwrap();

        eprintln!(
            "TIMING: export_archive zip median={zip_median:.2}ms spread=[{zip_min:.2}, {zip_max:.2}]ms (5 measured runs after 1 warmup), tar.gz median={tar_median:.2}ms spread=[{tar_min:.2}, {tar_max:.2}]ms (5 measured runs after 1 warmup)"
        );

        assert!(
            zip_median < 2000.0,
            "export_archive zip median {zip_median:.2}ms exceeded 2000ms"
        );
        assert!(
            tar_median < 2000.0,
            "export_archive tar.gz median {tar_median:.2}ms exceeded 2000ms"
        );
    }

    #[test]
    fn set_index_flag_with_sets_lists_clears_batch_leading_dash_and_rejects_untracked() {
        let dir = init_branch_test_repo();
        let root = dir.path();
        let path = root.to_str().unwrap().to_string();

        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        std::fs::write(root.join("-flag.txt"), "dash\n").unwrap();
        std::fs::write(root.join("untracked.txt"), "new\n").unwrap();
        git_text(root, &["add", "--", "a.txt", "b.txt", "-flag.txt"]).unwrap();
        git_text(root, &["commit", "-q", "-m", "add tracked files"]).unwrap();

        let mut judged = Vec::new();
        let (verdicts, count) = GitWriter::set_index_flag_with(
            &path,
            &["a.txt".into(), "-flag.txt".into()],
            IndexFlagAction::AssumeUnchanged,
            |argv| {
                judged.push(argv.iter().map(|w| (*w).to_string()).collect::<Vec<_>>());
                Ok(())
            },
        )
        .expect("assume-unchanged batch");
        assert_eq!(verdicts.len(), 1);
        assert_eq!(count, 2);
        assert_eq!(
            judged[0],
            vec![
                "git",
                "update-index",
                "--assume-unchanged",
                "--",
                "a.txt",
                "-flag.txt"
            ]
        );

        let (_, count) = GitWriter::set_index_flag_with(
            &path,
            &["b.txt".into(), "-flag.txt".into()],
            IndexFlagAction::SkipWorktree,
            |_| Ok(()),
        )
        .expect("skip-worktree batch");
        assert_eq!(count, 2);

        let flagged = crate::engine::GitReader::list_index_flagged_files(&path).unwrap();
        assert_eq!(flagged.len(), 3);
        assert!(flagged
            .iter()
            .any(|f| f.path == "-flag.txt" && f.assume_unchanged && f.skip_worktree));
        assert!(flagged
            .iter()
            .any(|f| f.path == "a.txt" && f.assume_unchanged && !f.skip_worktree));
        assert!(flagged
            .iter()
            .any(|f| f.path == "b.txt" && !f.assume_unchanged && f.skip_worktree));

        // Clearing assume-unchanged on -flag.txt leaves skip-worktree intact.
        GitWriter::set_index_flag_with(
            &path,
            &["a.txt".into(), "-flag.txt".into()],
            IndexFlagAction::NoAssumeUnchanged,
            |_| Ok(()),
        )
        .expect("clear assume-unchanged");
        let flagged = crate::engine::GitReader::list_index_flagged_files(&path).unwrap();
        assert_eq!(flagged.len(), 2);
        assert!(flagged
            .iter()
            .any(|f| f.path == "-flag.txt" && !f.assume_unchanged && f.skip_worktree));

        // Clearing skip-worktree leaves zero flagged files.
        GitWriter::set_index_flag_with(
            &path,
            &["b.txt".into(), "-flag.txt".into()],
            IndexFlagAction::NoSkipWorktree,
            |_| Ok(()),
        )
        .expect("clear skip-worktree");
        assert!(crate::engine::GitReader::list_index_flagged_files(&path)
            .unwrap()
            .is_empty());

        // Untracked files are rejected by git update-index with a clear error.
        let err = GitWriter::set_index_flag_with(
            &path,
            &["untracked.txt".into()],
            IndexFlagAction::AssumeUnchanged,
            |_| Ok(()),
        )
        .expect_err("untracked file must fail");
        assert!(
            err.message().contains("untracked.txt"),
            "unexpected error: {}",
            err.message()
        );
    }

    #[test]
    fn set_index_flag_with_reports_partial_application_on_later_chunk_failure() {
        let dir = init_branch_test_repo();
        let root = dir.path();
        let path = root.to_str().unwrap().to_string();

        let blob = String::from_utf8(
            git_with_stdin(root, &["hash-object", "-w", "--stdin"], b"ok\n").unwrap(),
        )
        .unwrap()
        .trim()
        .to_string();
        let mut index_info = String::new();
        let mut files = Vec::with_capacity(MAX_INDEX_CHUNK_PATHS + 1);
        for i in 0..MAX_INDEX_CHUNK_PATHS {
            let name = format!("tracked-{i:03}.txt");
            index_info.push_str(&format!("100644 blob {blob}\t{name}\n"));
            files.push(name);
        }
        git_with_stdin(
            root,
            &["update-index", "--index-info"],
            index_info.as_bytes(),
        )
        .unwrap();
        files.push("untracked-tail.txt".into());

        let err =
            GitWriter::set_index_flag_with(&path, &files, IndexFlagAction::AssumeUnchanged, |_| {
                Ok(())
            })
            .expect_err("second chunk with untracked file must fail");
        assert!(
            err.message().contains("partly applied"),
            "expected partial-application notice, got: {}",
            err.message()
        );
        assert_eq!(
            crate::engine::GitReader::list_index_flagged_files(&path)
                .unwrap()
                .len(),
            MAX_INDEX_CHUNK_PATHS
        );
    }

    #[test]
    #[ignore = "50k-file repeated-run latency benchmark; run with --ignored --nocapture"]
    fn bench_index_flag_50k_files_10_runs() {
        let dir = init_branch_test_repo();
        let root = dir.path();
        let path = root.to_str().unwrap().to_string();

        let blob = String::from_utf8(
            git_with_stdin(root, &["hash-object", "-w", "--stdin"], b"bench\n").unwrap(),
        )
        .unwrap()
        .trim()
        .to_string();
        let mut index_info = String::with_capacity(50_000 * 64);
        for i in 0..50_000usize {
            let d = i / 500;
            index_info.push_str(&format!("100644 blob {blob}\tdir_{d:03}/file_{i:05}.txt\n"));
        }
        git_with_stdin(
            root,
            &["update-index", "--index-info"],
            index_info.as_bytes(),
        )
        .unwrap();

        let target = vec!["dir_000/file_00000.txt".to_string()];
        let mut set_ms = Vec::with_capacity(10);
        let mut list_ms = Vec::with_capacity(10);
        let mut clear_ms = Vec::with_capacity(10);

        for _ in 0..10 {
            let t0 = std::time::Instant::now();
            GitWriter::set_index_flag_with(
                &path,
                &target,
                IndexFlagAction::AssumeUnchanged,
                |_| Ok(()),
            )
            .unwrap();
            set_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = std::time::Instant::now();
            let flagged = crate::engine::GitReader::list_index_flagged_files(&path).unwrap();
            list_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(flagged.len(), 1);

            let t2 = std::time::Instant::now();
            GitWriter::set_index_flag_with(
                &path,
                &target,
                IndexFlagAction::NoAssumeUnchanged,
                |_| Ok(()),
            )
            .unwrap();
            clear_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
        }

        let stats = |mut v: Vec<f64>| {
            v.sort_by(|a, b| a.total_cmp(b));
            let min = v[0];
            let max = v[v.len() - 1];
            let median = (v[4] + v[5]) / 2.0;
            (median, min, max)
        };
        let (set_med, set_min, set_max) = stats(set_ms);
        let (list_med, list_min, list_max) = stats(list_ms);
        let (clr_med, clr_min, clr_max) = stats(clear_ms);
        eprintln!(
            "BENCH_50K_10RUNS:\n  set_index_flag (assume-unchanged): median={set_med:.2}ms min={set_min:.2}ms max={set_max:.2}ms\n  list_index_flagged_files:          median={list_med:.2}ms min={list_min:.2}ms max={list_max:.2}ms\n  clear_index_flag (no-assume):      median={clr_med:.2}ms min={clr_min:.2}ms max={clr_max:.2}ms"
        );
    }
}

#[path = "git_writer_op_undo.rs"]
mod op_undo;

#[cfg(test)]
#[path = "git_writer_adv_tests.rs"]
mod adv_tests;

#[cfg(test)]
#[path = "git_writer_adv_l1_tests.rs"]
mod adv_l1_tests;

// Every case builds a `desktop::instance::Request`, which exists on macOS only.
#[cfg(all(test, target_os = "macos"))]
#[path = "git_writer_op_deadline_tests.rs"]
mod op_deadline_tests;

#[cfg(test)]
#[path = "git_writer_commit_graph_tests.rs"]
mod commit_graph_write_tests;

#[cfg(test)]
#[path = "git_writer_commit_graph_adv_tests.rs"]
mod commit_graph_adv_tests;
