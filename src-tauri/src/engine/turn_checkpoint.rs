//! Turn checkpoints: the files of a worktree as they stood at an agent turn
//! boundary, kept as a commit under a hidden ref so they can be listed and
//! diffed later. Capture, list and diff only: nothing here restores anything.
//!
//! A checkpoint is `commit-tree` over a tree built from a private copy of the
//! worktree's index (so Git's stat cache is reused and unchanged files are not
//! rehashed), with tracked changes staged by `add -u` and the admitted
//! untracked files staged by name. The commit's only parent is the `HEAD` it
//! was taken on.
//!
//! # Security-Impact Statement (`refs/gitpulse/turns/*`)
//!
//! - Namespace and authority: checkpoints live only under
//!   `refs/gitpulse/turns/<key>/<stamp>`.
//!   - **On macOS**, external hook processes are decide-only: they send
//!     `Request::RecordTurnCheckpoint` over the UID-authenticated single-instance
//!     mailbox only when `turn_checkpoints.enabled` is set (off by default), and
//!     the desktop app process (`serve_turn_checkpoint`) is the sole writer of
//!     refs and ledger rows. The app does not trust the hook for that:
//!     `serve_turn_checkpoint` reads the setting itself and, when it is off or
//!     unreadable, answers `skipped` before any Git process, ref or ledger row,
//!     so a hook of another version (or any local process that can reach the
//!     mailbox) cannot make a worktree capture while the person has the feature
//!     off. Requests are also bounded: at most [`crate::desktop::instance`]'s
//!     `MAX_CHECKPOINT_HANDLERS` (2) captures are in flight at once, a share of
//!     the mailbox's gate slots, and a further one is answered busy, so a burst
//!     of turn boundaries across many worktrees cannot occupy the mailbox or run
//!     unbounded Git work.
//!   - **Off macOS (Linux and Windows)**, there is no single-instance desktop
//!     mailbox, so the security boundary is intentionally relaxed: the
//!     `waylode-hook` process itself writes `refs/gitpulse/turns/*` and appends
//!     the ledger row directly after verifying repository trust
//!     (`repository_trust::require`) and `turn_checkpoints.enabled` (off by
//!     default), using the same `CaptureConfig::production()` secret redaction,
//!     `.env` exclusion, and untracked file caps, bounded by the hook's deadline
//!     and coordinated across processes via a per-worktree lock file inside the
//!     worktree's Git directory.
//!   - **In Mavi** on every OS, local threads (`MaviTarget::Local`) run inside
//!     the app/host process and invoke `capture_turn_checkpoint` directly at
//!     turn boundaries after the same trust and `turn_checkpoints.enabled`
//!     checks.
//!
//!   `<key>` hashes the branch ref name together with the worktree's own Git
//!   directory (or, for a detached `HEAD`, that directory alone), so two
//!   worktrees of one repository never read each other's checkpoints, even
//!   when a branch moves between them. Reads (`list`, `diff`) resolve ids only
//!   inside the caller's own key.
//! - What it never touches: the real index, `HEAD`, branch refs, the stash
//!   list, `.git/config` and every working file. The index used for staging is
//!   a private 0600 file removed on every exit path by an RAII guard;
//!   `core.splitIndex` and `core.fsmonitor` are forced off for the staging
//!   commands so no shared index or daemon state is written into the Git
//!   directory. The ref is created with an expected-absent old value, so a
//!   racing writer is never overwritten; pruning deletes with the expected old
//!   value.
//! - Secrets, fail closed: files Git already tracks are captured as they are
//!   in the worktree now, WITHOUT a credential scan: that includes uncommitted
//!   edits to tracked files and newly staged files, so a checkpoint can hold a
//!   secret the person typed into a tracked file and has not committed. It
//!   stays in the repository's own object store, under a ref no UI lists, and
//!   is bounded by retention (50 per worktree, 7 days). An untracked file is
//!   admitted only if its leaf name does not start with `.env` (so `.env`,
//!   `.env.local`, `.envrc`, `.env-local` and `.env_prod` are all omitted) and
//!   `dc_redact` (the one detector the commit-path leak scan and
//!   the ledger redactor read) finds no credential shape in its bytes. A file
//!   that cannot be read, is larger than the per-file scan limit, or is not a
//!   regular file or symlink (a FIFO is never opened) is omitted. If the scan
//!   errors or exceeds its time bound, or the candidates exceed the file or
//!   byte cap, NO untracked file is admitted. Every omission is counted in the
//!   result, the commit message and the ledger row, so a partial snapshot is
//!   never read as a whole one. A file changed between the scan and the
//!   staging is hashed as it then is: the scan is a gate on what was read, not
//!   a lock.
//! - Bounds: every Git call runs under the repository's Git runner (spawn
//!   gate, environment scrub, output cap, 90 s deadline); a capture that hits
//!   one is `failed`, never `captured`. List and diff output are capped and say
//!   when they were cut. The label is redacted, stripped of control characters
//!   and cut to [`MAX_LABEL_CHARS`]; the session id is reduced to a safe
//!   alphabet.
//! - Concurrency: a per-worktree capture guard (in-process set plus an
//!   advisory lock file `<git-dir>/waylode-turn-checkpoint.lock` across
//!   processes), not the repository mutation lock, so a long capture never
//!   blocks a user's commit. A second request for a worktree whose capture is
//!   running is answered `coalesced`.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

// Only the macOS handler resolves a request's cwd to its repository root.
#[cfg(target_os = "macos")]
use crate::engine::git_cli::find_git_root;
use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text_capped, git_with_index, resolve_git_common_dir,
    sandbox_join, validate_repo, validate_repo_git_safe,
};
use crate::engine::git_writer::{
    absent_oid_for_len, is_full_oid, repo_mutation_lock, validate_oid, validate_ref_name,
    GitWriter, MAX_OPS, MAX_REFERENCE_NAME_LENGTH, OP_EXPIRY_SECS, SNAPSHOT_IDENTITY_ARGS,
};
use crate::engine::process::BoundedRun;

/// Ref prefix under which turn checkpoints are stored.
pub const TURN_REF_PREFIX: &str = "refs/gitpulse/turns/";
/// Checkpoints kept per worktree key (mirrors `git_writer::MAX_OPS`).
pub const MAX_TURN_CHECKPOINTS: usize = 50;
/// Checkpoint retention in seconds (mirrors `git_writer::OP_EXPIRY_SECS`).
pub const TURN_EXPIRY_SECS: u64 = 7 * 24 * 3600;
/// Untracked files one capture will consider. A worktree with more is almost
/// always a build output or dependency tree that is not ignored; hashing it
/// every turn would cost more than the checkpoint is worth.
pub const MAX_UNTRACKED_FILES: usize = 5_000;
/// Total size, by `stat`, of the untracked files one capture will consider.
pub const MAX_UNTRACKED_BYTES: u64 = 256 * 1024 * 1024;
/// The largest untracked file read for the secret scan. A larger one is
/// omitted rather than admitted unscanned.
pub const MAX_SCAN_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Wall-clock bound on the secret scan of one capture.
pub const SCAN_BUDGET: Duration = Duration::from_secs(20);
/// Longest label kept, in characters.
pub const MAX_LABEL_CHARS: usize = 200;
/// Most checkpoints one list call returns.
pub const MAX_LIST_LIMIT: usize = 200;
/// Bytes of patch one diff call returns.
pub const MAX_DIFF_BYTES: usize = 256 * 1024;
/// Maximum file paths returned in a rewind preview payload.
const MAX_PREVIEW_FILES: usize = 200;
/// Bytes of `--numstat` read per listed checkpoint.
const MAX_STAT_BYTES: usize = 256 * 1024;
const MAX_SESSION_CHARS: usize = 96;
const KEY_HEX_CHARS: usize = 16;
const STAMP_DIGITS: usize = 16;
/// Retries of the create-only ref when the stamp is already taken.
const REF_CREATE_ATTEMPTS: usize = 8;

/// Git options every staging command runs with: no shared index and no
/// fsmonitor daemon may be written or started on the checkpoint's behalf.
const STAGING_FLAGS: [&str; 4] = ["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"];

/// Which turn boundary a checkpoint was taken at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEvent {
    TurnStart,
    TurnEnd,
}

impl TurnEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            TurnEvent::TurnStart => "turn_start",
            TurnEvent::TurnEnd => "turn_end",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "turn_start" => Some(TurnEvent::TurnStart),
            "turn_end" => Some(TurnEvent::TurnEnd),
            _ => None,
        }
    }
}

/// How one capture attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureOutcome {
    /// A new checkpoint ref was written.
    Captured,
    /// The newest checkpoint already has this tree and parent; nothing written.
    Unchanged,
    /// Another capture of this worktree was running; this request did nothing.
    Coalesced,
    /// The worktree is in a state that cannot be captured (reason stated).
    Skipped,
    /// A step failed or hit a bound (reason stated). Nothing was captured.
    Failed,
}

impl CaptureOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureOutcome::Captured => "captured",
            CaptureOutcome::Unchanged => "unchanged",
            CaptureOutcome::Coalesced => "coalesced",
            CaptureOutcome::Skipped => "skipped",
            CaptureOutcome::Failed => "failed",
        }
    }
}

/// What a checkpoint left out of the untracked files, and why. A checkpoint
/// with any omission is partial; a reader must be able to tell.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omissions {
    /// Untracked, non-ignored paths Git listed.
    pub untracked_found: usize,
    /// Of those, how many are in the checkpoint's tree.
    pub untracked_admitted: usize,
    /// Files whose leaf name starts with `.env`.
    pub env_files: usize,
    /// Files in which the leak scanner found a credential shape.
    pub secret_flagged: usize,
    /// Files that were unreadable, vanished, or not a regular file or symlink.
    pub unreadable_or_special: usize,
    /// Files larger than [`MAX_SCAN_FILE_BYTES`]: never scanned, so never taken.
    pub too_large: usize,
    /// Nested repositories (listed by Git as a directory).
    pub nested_repos: usize,
    /// GitPulse's own `.devcouncil/` state.
    pub tool_state: usize,
    /// Set when NO untracked file was admitted: `cap_exceeded`, `scan_failed`,
    /// `scan_timeout` or `listing_failed`.
    pub wholesale: Option<String>,
    /// The numbers or error behind `wholesale`.
    pub wholesale_detail: Option<String>,
    pub cap_files: usize,
    pub cap_bytes: u64,
    /// Bytes, by `stat`, of the files considered (0 when never summed).
    pub found_bytes: u64,
}

impl Omissions {
    pub fn untracked_omitted(&self) -> usize {
        self.untracked_found.saturating_sub(self.untracked_admitted)
    }

    /// True when the checkpoint holds less than the whole worktree.
    pub fn is_partial(&self) -> bool {
        self.untracked_omitted() > 0 || self.wholesale.is_some()
    }

    fn trailer(&self) -> String {
        format!(
            "found={} admitted={} env={} flagged={} unreadable={} toolarge={} nested={} state={} wholesale={} cap_files={} cap_bytes={} found_bytes={}",
            self.untracked_found,
            self.untracked_admitted,
            self.env_files,
            self.secret_flagged,
            self.unreadable_or_special,
            self.too_large,
            self.nested_repos,
            self.tool_state,
            self.wholesale.as_deref().unwrap_or("-"),
            self.cap_files,
            self.cap_bytes,
            self.found_bytes,
        )
    }

    fn from_trailer(value: &str) -> Self {
        let mut out = Omissions::default();
        for token in value.split_whitespace() {
            let Some((key, val)) = token.split_once('=') else {
                continue;
            };
            let number = || val.parse::<u64>().unwrap_or(0);
            match key {
                "found" => out.untracked_found = number() as usize,
                "admitted" => out.untracked_admitted = number() as usize,
                "env" => out.env_files = number() as usize,
                "flagged" => out.secret_flagged = number() as usize,
                "unreadable" => out.unreadable_or_special = number() as usize,
                "toolarge" => out.too_large = number() as usize,
                "nested" => out.nested_repos = number() as usize,
                "state" => out.tool_state = number() as usize,
                "wholesale" if val != "-" && !val.is_empty() => {
                    out.wholesale = Some(val.chars().take(40).collect());
                }
                "cap_files" => out.cap_files = number() as usize,
                "cap_bytes" => out.cap_bytes = number(),
                "found_bytes" => out.found_bytes = number(),
                _ => {}
            }
        }
        out
    }
}

/// The answer to one capture attempt. Never an error: an attempt that could
/// not capture says `skipped` or `failed` with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureResult {
    pub outcome: CaptureOutcome,
    pub event: TurnEvent,
    pub reason: Option<String>,
    pub key: Option<String>,
    /// The stamp: the checkpoint's id within its worktree key.
    pub id: Option<String>,
    pub ref_name: Option<String>,
    pub commit: Option<String>,
    pub tree: Option<String>,
    pub head: Option<String>,
    pub omissions: Omissions,
    /// Checkpoints deleted by this capture's prune.
    pub pruned: usize,
    /// Why the prune could not finish; the capture itself still stands.
    pub prune_error: Option<String>,
}

impl CaptureResult {
    fn bare(outcome: CaptureOutcome, event: TurnEvent, reason: Option<String>) -> Self {
        CaptureResult {
            outcome,
            event,
            reason,
            key: None,
            id: None,
            ref_name: None,
            commit: None,
            tree: None,
            head: None,
            omissions: Omissions::default(),
            pruned: 0,
            prune_error: None,
        }
    }
}

/// What a capture is asked to record.
#[derive(Debug, Clone, Copy)]
pub struct CaptureRequest<'a> {
    pub event: TurnEvent,
    pub session_id: Option<&'a str>,
    pub label: Option<&'a str>,
}

/// Limits and seams of one capture. [`CaptureConfig::production`] is what the
/// app uses; tests take the clock and every limit as parameters.
#[derive(Clone)]
pub struct CaptureConfig {
    pub now_ms: u64,
    pub max_keep: usize,
    pub expiry_secs: u64,
    pub max_untracked_files: usize,
    pub max_untracked_bytes: u64,
    pub scan_budget: Duration,
    /// Where the private index is created; the user cache directory, else the
    /// system temporary directory, when absent.
    pub index_dir: Option<PathBuf>,
    /// `Ok(true)` when the bytes carry a credential shape; `Err` when the scan
    /// could not run.
    pub scanner: fn(&[u8]) -> Result<bool, String>,
    #[cfg(test)]
    pub inject_failure: Option<&'static str>,
}

impl CaptureConfig {
    pub fn production() -> Self {
        CaptureConfig {
            now_ms: crate::ledger::ids::now_millis(),
            max_keep: MAX_TURN_CHECKPOINTS,
            expiry_secs: TURN_EXPIRY_SECS,
            max_untracked_files: MAX_UNTRACKED_FILES,
            max_untracked_bytes: MAX_UNTRACKED_BYTES,
            scan_budget: SCAN_BUDGET,
            index_dir: None,
            scanner: scan_for_secrets,
            #[cfg(test)]
            inject_failure: None,
        }
    }
}

/// The repository's one credential detector, over raw bytes.
fn scan_for_secrets(bytes: &[u8]) -> Result<bool, String> {
    Ok(dc_redact::contains_secret(&String::from_utf8_lossy(bytes)))
}

enum Stop {
    Skip(String),
    Fail(String),
}

fn fail<T>(error: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Fail(error.into()))
}

impl From<String> for Stop {
    fn from(error: String) -> Self {
        Stop::Fail(error)
    }
}

/// Runs git in `repo` through the repository's runner, returning the finished
/// run whatever its exit status and refusing a truncated one.
fn run(repo: &Path, args: &[&str]) -> Result<BoundedRun, String> {
    git_captured(repo, args)
        .and_then(|run| run.require_complete("git"))
        .map_err(|e| e.message().to_string())
}

fn stderr_text(run: &BoundedRun) -> String {
    String::from_utf8_lossy(&run.stderr[..run.stderr.len().min(500)])
        .trim()
        .to_string()
}

fn run_ok(repo: &Path, args: &[&str]) -> Result<String, String> {
    let finished = run(repo, args)?;
    if !finished.success {
        return Err(format!(
            "git {} failed: {}",
            crate::engine::git_cli::subcommand(args),
            stderr_text(&finished)
        ));
    }
    Ok(String::from_utf8_lossy(&finished.stdout).trim().to_string())
}

// ── per-worktree capture guard ────────────────────────────────────────────────

fn running() -> &'static Mutex<HashSet<PathBuf>> {
    static RUNNING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Name of the per-worktree advisory lock file placed inside the worktree's
/// Git directory so concurrent `waylode-hook` / app processes coalesce instead
/// of racing. Never unlinked on drop to avoid lock-file unlink races.
const CAPTURE_LOCK_FILE: &str = "waylode-turn-checkpoint.lock";

fn resolve_worktree_git_dir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        if let Ok(text) = std::fs::read_to_string(&dot_git) {
            if let Some(rest) = text.trim().strip_prefix("gitdir:") {
                let raw = Path::new(rest.trim());
                let resolved = if raw.is_absolute() {
                    raw.to_path_buf()
                } else {
                    worktree.join(raw)
                };
                if resolved.is_dir() {
                    return Some(resolved);
                }
            }
        }
    }
    run_ok(worktree, &["rev-parse", "--absolute-git-dir"])
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

fn try_lock_worktree_file(worktree: &Path) -> Result<Option<std::fs::File>, ()> {
    let Some(git_dir) = resolve_worktree_git_dir(worktree) else {
        return Ok(None);
    };
    let lock_path = git_dir.join(CAPTURE_LOCK_FILE);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let Ok(file) = options.open(&lock_path) else {
        // If we cannot open the lock file (e.g. read-only git dir), let the
        // capture path surface the real error rather than misreporting busy.
        return Ok(None);
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(()),
        Err(std::fs::TryLockError::Error(_)) => Ok(None),
    }
}

/// Held for the length of one capture of one worktree, both in-process and
/// across processes via an advisory file lock inside the worktree's Git dir.
struct CaptureGuard {
    worktree: PathBuf,
    _file_lock: Option<std::fs::File>,
}

impl CaptureGuard {
    fn try_acquire(worktree: &Path) -> Option<Self> {
        let mut set = running()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !set.insert(worktree.to_path_buf()) {
            return None;
        }
        drop(set);
        let file_lock = match try_lock_worktree_file(worktree) {
            Ok(file) => file,
            Err(()) => {
                running()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(worktree);
                return None;
            }
        };
        Some(CaptureGuard {
            worktree: worktree.to_path_buf(),
            _file_lock: file_lock,
        })
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        // Explicitly unlock before closing so a sibling thread's forked
        // pre-exec child holding a transient copy of the open file description
        // cannot keep the `flock` held after this guard drops. Release the file
        // lock before clearing the in-process set so another thread in this
        // process cannot observe the set free while the file lock is still held.
        if let Some(file) = self._file_lock.take() {
            let _ = file.unlock();
        }
        running()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.worktree);
    }
}

// ── private temporary index ───────────────────────────────────────────────────

/// A private index file, removed (with its lock sibling) however the capture
/// ends: normal return, early error, or a panic unwinding through it.
struct TempIndex {
    path: PathBuf,
}

impl TempIndex {
    fn create(dir: Option<&Path>) -> Result<Self, String> {
        let dir = match dir {
            Some(dir) => dir.to_path_buf(),
            None => default_index_dir(),
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = format!(
            "gitpulse-turn-index-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let path = dir.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&path)
            .map_err(|e| format!("cannot create the private index {}: {e}", path.display()))?;
        Ok(TempIndex { path })
    }

    /// Seeds the file with the bytes of `source`, the worktree's real index.
    /// `Ok(false)` when there is no real index to copy.
    fn seed_from(&self, source: &Path) -> Result<bool, String> {
        let mut input = match std::fs::File::open(source) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("cannot read the index {}: {e}", source.display())),
        };
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)
            .map_err(|e| format!("cannot open the private index: {e}"))?;
        std::io::copy(&mut input, &mut output)
            .map_err(|e| format!("cannot copy the index: {e}"))?;
        // Git treats an index entry as racily clean, and compares its content
        // instead of trusting its cached stat, when the entry's cached mtime
        // is not older than the index file's own mtime. A copy stamped "now"
        // is newer than every entry, so no entry would look racy and each
        // would be trusted from its cached stat. An entry that was racily
        // clean against the original index (edited in the same tick it was
        // staged, at the same size) would then be trusted too, and `add -u`
        // would miss the edit. Carrying the source's mtime over keeps exactly
        // the entries that were racy in the original racy in the copy. If the
        // time cannot be carried, this is a seed failure and the caller falls
        // back to `read-tree HEAD`.
        let modified = input
            .metadata()
            .and_then(|meta| meta.modified())
            .map_err(|e| format!("cannot read the index modified time: {e}"))?;
        output
            .set_modified(modified)
            .map_err(|e| format!("cannot set the private index modified time: {e}"))?;
        Ok(true)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

#[cfg(test)]
fn default_index_dir() -> PathBuf {
    // A test must not write into the developer's real cache directory.
    std::env::temp_dir().join("gitpulse-turn-checkpoint-tests")
}

#[cfg(not(test))]
fn default_index_dir() -> PathBuf {
    let base = crate::tool_config::default_cache_dir().unwrap_or_else(std::env::temp_dir);
    let dir = base.join("turn-checkpoints");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir);
    }
    dir
}

// ── keys, stamps, refs ────────────────────────────────────────────────────────

/// The key of a worktree's line of work. Includes the worktree's own Git
/// directory, so a branch moved to another worktree starts a new line there.
pub fn worktree_key(branch: Option<&str>, git_dir: &Path) -> String {
    let mut hasher = Sha256::new();
    match branch {
        Some(branch) => {
            hasher.update(b"branch\0");
            hasher.update(branch.as_bytes());
        }
        None => hasher.update(b"detached"),
    }
    hasher.update(b"\0");
    hasher.update(git_dir.as_os_str().as_encoded_bytes());
    hasher
        .finalize()
        .iter()
        .take(KEY_HEX_CHARS / 2)
        .fold(String::new(), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn valid_key(key: &str) -> bool {
    key.len() == KEY_HEX_CHARS && key.bytes().all(|b| b.is_ascii_hexdigit())
}

fn stamp_text(stamp_ms: u64) -> String {
    format!("{stamp_ms:0width$}", width = STAMP_DIGITS)
}

fn valid_stamp(stamp: &str) -> bool {
    !stamp.is_empty() && stamp.len() <= 20 && stamp.bytes().all(|b| b.is_ascii_digit())
}

fn ref_for(key: &str, stamp: &str) -> String {
    format!("{TURN_REF_PREFIX}{key}/{stamp}")
}

#[derive(Debug, Clone)]
struct Tip {
    key: String,
    stamp_ms: u64,
    stamp: String,
    ref_name: String,
    oid: String,
}

/// Every well-formed checkpoint ref under `prefix`, oldest first. A ref that
/// does not parse as `<key>/<digits>` is not a checkpoint and is ignored.
fn list_tips(repo: &Path, prefix: &str) -> Result<Vec<Tip>, String> {
    let out = run_ok(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            prefix,
        ],
    )?;
    let mut tips = Vec::new();
    for line in out.lines() {
        let Some((ref_name, oid)) = line.split_once('\0') else {
            continue;
        };
        let Some(rest) = ref_name.strip_prefix(TURN_REF_PREFIX) else {
            continue;
        };
        let Some((key, stamp)) = rest.split_once('/') else {
            continue;
        };
        if !valid_key(key) || !valid_stamp(stamp) || validate_oid(oid).is_err() {
            continue;
        }
        let Ok(stamp_ms) = stamp.parse::<u64>() else {
            continue;
        };
        tips.push(Tip {
            key: key.to_string(),
            stamp_ms,
            stamp: stamp.to_string(),
            ref_name: ref_name.to_string(),
            oid: oid.to_string(),
        });
    }
    tips.sort_by_key(|tip| (tip.key.clone(), tip.stamp_ms));
    Ok(tips)
}

/// Extracts the tree and first parent headers from raw `git cat-file commit` output.
fn parse_commit_tree_and_parent(oid: &str, text: &str) -> Result<(String, Option<String>), String> {
    let mut tree = None;
    let mut parent = None;
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("tree ") {
            tree = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("parent ") {
            parent.get_or_insert_with(|| value.to_string());
        }
    }
    let tree = tree.ok_or_else(|| format!("commit {oid} has no tree"))?;
    Ok((tree, parent))
}

/// The tree and first parent of a commit.
fn commit_tree_and_parent(repo: &Path, oid: &str) -> Result<(String, Option<String>), String> {
    let text = run_ok(repo, &["cat-file", "commit", oid])?;
    parse_commit_tree_and_parent(oid, &text)
}

// ── sanitizing ────────────────────────────────────────────────────────────────

/// A one-line label safe to put in a commit subject: secrets redacted,
/// control characters and runs of whitespace collapsed to one space, cut to
/// [`MAX_LABEL_CHARS`].
pub fn sanitize_label(label: &str) -> String {
    let redacted = crate::ledger::redact::text(label);
    let mut out = String::new();
    let mut pending_space = false;
    for ch in redacted.chars() {
        if ch.is_control() || ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
        if out.chars().count() >= MAX_LABEL_CHARS {
            break;
        }
    }
    out
}

/// A session id reduced to `[A-Za-z0-9._:-]`, other characters replaced by
/// `_`, cut to [`MAX_SESSION_CHARS`]. Empty becomes `none`.
pub fn sanitize_session(session: Option<&str>) -> String {
    let cleaned: String = session
        .unwrap_or("")
        .trim()
        .chars()
        .take(MAX_SESSION_CHARS)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "none".to_string()
    } else {
        cleaned
    }
}

// ── untracked files ───────────────────────────────────────────────────────────

fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

enum Candidate {
    File(PathBuf),
    Symlink(PathBuf),
}

fn is_env_name(name: &[u8]) -> bool {
    name.starts_with(b".env")
}

/// Reads at most `limit` bytes of a regular file without ever blocking on a
/// special file: opened non-blocking and without following a symlink, and
/// re-checked as a regular file once open.
fn read_regular_bounded(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

struct Untracked {
    admitted: Vec<Vec<u8>>,
    omissions: Omissions,
}

fn wholesale(mut omissions: Omissions, code: &str, detail: String) -> Untracked {
    omissions.untracked_admitted = 0;
    omissions.wholesale = Some(code.to_string());
    omissions.wholesale_detail = Some(detail);
    Untracked {
        admitted: Vec::new(),
        omissions,
    }
}

/// Decides which untracked files may enter the checkpoint. Every path that is
/// not admitted is counted under the reason it was left out.
fn admit_untracked(repo: &Path, index: &Path, cfg: &CaptureConfig) -> Untracked {
    let mut om = Omissions {
        cap_files: cfg.max_untracked_files,
        cap_bytes: cfg.max_untracked_bytes,
        ..Omissions::default()
    };
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["ls-files", "--others", "--exclude-standard", "-z"]);
    let listing = match git_with_index(repo, index, &args, b"") {
        Ok(bytes) => bytes,
        Err(e) => return wholesale(om, "listing_failed", e.message().to_string()),
    };
    let entries: Vec<&[u8]> = listing
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    om.untracked_found = entries.len();
    if entries.is_empty() {
        return Untracked {
            admitted: Vec::new(),
            omissions: om,
        };
    }
    if entries.len() > cfg.max_untracked_files {
        let detail = format!(
            "{} untracked files exceed the cap of {}",
            entries.len(),
            cfg.max_untracked_files
        );
        return wholesale(om, "cap_exceeded", detail);
    }

    let mut candidates: Vec<(Vec<u8>, Candidate)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in entries {
        if entry.ends_with(b"/") {
            om.nested_repos += 1;
            continue;
        }
        if entry.starts_with(b".devcouncil/") || entry.starts_with(b".devmap/") {
            om.tool_state += 1;
            continue;
        }
        let name = entry.rsplit(|b| *b == b'/').next().unwrap_or(entry);
        if is_env_name(name) {
            om.env_files += 1;
            continue;
        }
        let Some(relative) = path_from_bytes(entry) else {
            om.unreadable_or_special += 1;
            continue;
        };
        let full = repo.join(&relative);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            om.unreadable_or_special += 1;
            continue;
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            candidates.push((entry.to_vec(), Candidate::Symlink(full)));
        } else if kind.is_file() {
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > cfg.max_untracked_bytes {
                om.found_bytes = total_bytes;
                let detail = format!(
                    "{} untracked files hold at least {total_bytes} bytes; the cap is {}",
                    om.untracked_found, cfg.max_untracked_bytes
                );
                return wholesale(om, "cap_exceeded", detail);
            }
            candidates.push((entry.to_vec(), Candidate::File(full)));
        } else {
            om.unreadable_or_special += 1;
        }
    }
    om.found_bytes = total_bytes;

    let started = Instant::now();
    let mut admitted = Vec::new();
    for (entry, candidate) in candidates {
        if started.elapsed() > cfg.scan_budget {
            let detail = format!("the scan passed its {:?} bound", cfg.scan_budget);
            return wholesale(om, "scan_timeout", detail);
        }
        let read = match &candidate {
            Candidate::Symlink(path) => std::fs::read_link(path)
                .map(|target| Some(target.to_string_lossy().into_owned().into_bytes())),
            Candidate::File(path) => read_regular_bounded(path, MAX_SCAN_FILE_BYTES),
        };
        let bytes = match read {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                om.too_large += 1;
                continue;
            }
            Err(_) => {
                om.unreadable_or_special += 1;
                continue;
            }
        };
        match (cfg.scanner)(&bytes) {
            Ok(false) => admitted.push(entry),
            Ok(true) => om.secret_flagged += 1,
            Err(e) => return wholesale(om, "scan_failed", e),
        }
    }
    om.untracked_admitted = admitted.len();
    Untracked {
        admitted,
        omissions: om,
    }
}

/// Stages `paths` (literal, NUL-separated on stdin) into the private index.
/// A path that vanished between the scan and here is dropped and the rest
/// retried once: an agent's temporary file must not fail a whole capture.
fn stage_untracked(
    repo: &Path,
    index: &Path,
    paths: &mut Vec<Vec<u8>>,
    omissions: &mut Omissions,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    for attempt in 0..2 {
        let mut stdin = Vec::new();
        for path in paths.iter() {
            stdin.extend_from_slice(path);
            stdin.push(0);
        }
        let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
        args.extend([
            "--literal-pathspecs",
            "add",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]);
        match git_with_index(repo, index, &args, &stdin) {
            Ok(_) => return Ok(()),
            Err(e) if attempt == 0 => {
                let before = paths.len();
                paths.retain(|path| {
                    path_from_bytes(path)
                        .is_some_and(|p| std::fs::symlink_metadata(repo.join(p)).is_ok())
                });
                let dropped = before - paths.len();
                if dropped == 0 {
                    return Err(e.message().to_string());
                }
                omissions.unreadable_or_special += dropped;
                omissions.untracked_admitted = paths.len();
            }
            Err(e) => return Err(e.message().to_string()),
        }
    }
    Err("staging untracked files did not settle".into())
}

// ── capture ───────────────────────────────────────────────────────────────────

fn resolve_head(repo: &Path) -> Result<Option<String>, String> {
    let finished = run(repo, &["rev-parse", "--verify", "-q", "HEAD^{commit}"])?;
    if finished.success {
        let oid = String::from_utf8_lossy(&finished.stdout).trim().to_string();
        validate_oid(&oid).map_err(|e| e.message().to_string())?;
        return Ok(Some(oid));
    }
    if finished.status_code == 1 && finished.stderr.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    Err(format!("cannot resolve HEAD: {}", stderr_text(&finished)))
}

fn resolve_branch(repo: &Path) -> Result<Option<String>, String> {
    let finished = run(repo, &["symbolic-ref", "-q", "HEAD"])?;
    if finished.success {
        let name = String::from_utf8_lossy(&finished.stdout).trim().to_string();
        return Ok((!name.is_empty()).then_some(name));
    }
    if finished.status_code == 1 {
        return Ok(None);
    }
    Err(format!("cannot read HEAD: {}", stderr_text(&finished)))
}

/// Identity of this worktree's line of work: its key, branch and Git dir.
struct Line {
    key: String,
    branch: Option<String>,
}

fn resolve_line(repo: &Path) -> Result<Line, String> {
    let branch = resolve_branch(repo)?;
    let git_dir = run_ok(repo, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = std::fs::canonicalize(&git_dir).unwrap_or_else(|_| PathBuf::from(git_dir));
    Ok(Line {
        key: worktree_key(branch.as_deref(), &git_dir),
        branch,
    })
}

/// Takes one checkpoint of the worktree at `repo_path`. Never panics and
/// never errors: the outcome says what happened.
pub fn capture_turn_checkpoint(
    repo_path: &str,
    request: &CaptureRequest<'_>,
    cfg: &CaptureConfig,
) -> CaptureResult {
    let repo = match validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(e) => {
            return CaptureResult::bare(
                CaptureOutcome::Failed,
                request.event,
                Some(e.message().to_string()),
            )
        }
    };
    let Some(_guard) = CaptureGuard::try_acquire(&repo) else {
        return CaptureResult::bare(
            CaptureOutcome::Coalesced,
            request.event,
            Some("a capture of this worktree is already running".into()),
        );
    };
    match capture_inner(&repo, request, cfg) {
        Ok(result) => result,
        Err(Stop::Skip(reason)) => {
            CaptureResult::bare(CaptureOutcome::Skipped, request.event, Some(reason))
        }
        Err(Stop::Fail(reason)) => {
            CaptureResult::bare(CaptureOutcome::Failed, request.event, Some(reason))
        }
    }
}

/// Result of capturing a worktree snapshot into a Git ODB tree object without
/// creating any refs or touching the user's real index, `HEAD`, or branches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeCapture {
    pub tree_oid: String,
    pub omissions: Omissions,
}

/// Validates that `path` is a plain relative path inside the worktree: no root,
/// no `..`, no NUL or line breaks, at most 4096 bytes.
fn safe_relative_tree_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.contains(['\0', '\n', '\r'])
        && Path::new(path).components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

/// Builds a Git ODB tree object for the current worktree state using a private
/// temporary index (`core.fsmonitor=false`, `core.splitIndex=false`), `add -u`,
/// and fail-closed secret-scanned untracked file admission. Never touches the
/// real index, `HEAD`, or any branch ref.
fn build_worktree_tree(
    repo: &Path,
    cfg: &CaptureConfig,
    seed_from_head_if_missing: bool,
) -> Result<(String, Omissions), Stop> {
    let temp = TempIndex::create(cfg.index_dir.as_deref())?;
    let real_index = run_ok(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    // An index that is absent or cannot be copied is seeded from HEAD instead:
    // never an empty index when HEAD exists, which would read as "every tracked
    // file deleted".
    if !matches!(temp.seed_from(Path::new(&real_index)), Ok(true)) {
        let _ = std::fs::write(&temp.path, b"");
        if seed_from_head_if_missing {
            let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
            args.extend(["read-tree", "HEAD"]);
            git_with_index(repo, &temp.path, &args, b"")
                .map_err(|e| Stop::Fail(e.message().to_string()))?;
        }
    }

    // A parked merge, rebase or cherry-pick leaves unmerged entries, which
    // `add -u` would resolve by staging the working file. Look first.
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["ls-files", "--unmerged", "-z"]);
    let unmerged = git_with_index(repo, &temp.path, &args, b"")
        .map_err(|e| Stop::Fail(e.message().to_string()))?;
    if !unmerged.is_empty() {
        return Err(Stop::Skip(
            "the index holds unmerged entries: a merge or rebase is parked".into(),
        ));
    }

    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["add", "-u"]);
    git_with_index(repo, &temp.path, &args, b"")
        .map_err(|e| Stop::Fail(e.message().to_string()))?;

    #[cfg(test)]
    if cfg.inject_failure == Some("after_tracked") {
        return fail("injected failure after staging tracked changes");
    }

    let mut untracked = admit_untracked(repo, &temp.path, cfg);
    stage_untracked(
        repo,
        &temp.path,
        &mut untracked.admitted,
        &mut untracked.omissions,
    )?;
    let omissions = untracked.omissions;

    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.push("write-tree");
    let tree_out = git_with_index(repo, &temp.path, &args, b"")
        .map_err(|e| Stop::Fail(e.message().to_string()))?;
    let tree = String::from_utf8_lossy(&tree_out).trim().to_string();
    validate_oid(&tree).map_err(|e| Stop::Fail(e.message().to_string()))?;
    drop(temp);
    Ok((tree, omissions))
}

/// Captures the current worktree state into an ODB tree object using a private
/// temporary index, without creating any refs or touching the real index/HEAD.
pub fn capture_worktree_tree(repo: &Path, cfg: &CaptureConfig) -> Result<TreeCapture, String> {
    let validated =
        validate_repo_git_safe(&repo.to_string_lossy()).map_err(|e| e.message().to_string())?;
    let has_head = resolve_head(&validated)?.is_some();
    match build_worktree_tree(&validated, cfg, has_head) {
        Ok((tree_oid, omissions)) => Ok(TreeCapture {
            tree_oid,
            omissions,
        }),
        Err(Stop::Skip(reason)) | Err(Stop::Fail(reason)) => Err(reason),
    }
}

/// Diffs a single file between two Git ODB tree OIDs (`start_tree..end_tree`),
/// bounded to `max_bytes` and secret-redacted. Returns `(patch, truncated)`.
pub fn diff_tree_to_tree(
    repo: &Path,
    start_tree: &str,
    end_tree: &str,
    path: &str,
    max_bytes: usize,
) -> Result<(String, bool), String> {
    validate_oid(start_tree).map_err(|e| e.message().to_string())?;
    validate_oid(end_tree).map_err(|e| e.message().to_string())?;
    if !safe_relative_tree_path(path) {
        return Err("That path is not inside this worktree.".into());
    }
    let validated =
        validate_repo_git_safe(&repo.to_string_lossy()).map_err(|e| e.message().to_string())?;
    let (text, incomplete) = git_text_capped(
        &validated,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            start_tree,
            end_tree,
            "--",
            path,
        ],
        max_bytes,
    )
    .map_err(|e| e.message().to_string())?;
    Ok((dc_redact::redact_secrets(&text), incomplete.is_some()))
}

/// Diffs a single file between a start tree OID and the current worktree (for a
/// live, in-progress turn), including newly created untracked files absent from
/// `start_tree`. Bounded to `max_bytes` and secret-redacted.
pub fn diff_tree_to_worktree(
    repo: &Path,
    start_tree: &str,
    path: &str,
    max_bytes: usize,
) -> Result<(String, bool), String> {
    validate_oid(start_tree).map_err(|e| e.message().to_string())?;
    if !safe_relative_tree_path(path) {
        return Err("That path is not inside this worktree.".into());
    }
    let validated =
        validate_repo_git_safe(&repo.to_string_lossy()).map_err(|e| e.message().to_string())?;
    let (mut text, incomplete) = git_text_capped(
        &validated,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            start_tree,
            "--",
            path,
        ],
        max_bytes,
    )
    .map_err(|e| e.message().to_string())?;
    let mut truncated = incomplete.is_some();

    if text.is_empty() && validated.join(path).is_file() {
        let spec = format!("{start_tree}:{path}");
        let in_start_tree = run(&validated, &["cat-file", "-e", &spec])
            .map(|r| r.success)
            .unwrap_or(false);
        if !in_start_tree {
            // Newly created untracked file during a live turn: `git diff --no-index`
            // exits 1 when the files differ, so use `git_captured` and cap manually.
            let finished = git_captured(
                &validated,
                &[
                    "diff",
                    "--no-index",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--no-renames",
                    "--",
                    "/dev/null",
                    path,
                ],
            )
            .map_err(|e| e.message().to_string())?;
            truncated = finished.stdout.len() > max_bytes || finished.incomplete.is_some();
            let slice = &finished.stdout[..finished.stdout.len().min(max_bytes)];
            text = String::from_utf8_lossy(slice).into_owned();
        }
    }
    Ok((dc_redact::redact_secrets(&text), truncated))
}

/// Reads `<tree_oid>:<path>` from the local Git ODB for turn-scoped context
/// expansion. Returns `Ok(None)` when the path does not exist in that tree, is
/// binary (contains NUL bytes), or exceeds `max_bytes`.
pub fn read_tree_file(
    repo: &Path,
    tree_oid: &str,
    path: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    validate_oid(tree_oid).map_err(|e| e.message().to_string())?;
    if !safe_relative_tree_path(path) {
        return Err("That path is not inside this worktree.".into());
    }
    let validated =
        validate_repo_git_safe(&repo.to_string_lossy()).map_err(|e| e.message().to_string())?;
    let spec = format!("{tree_oid}:{path}");
    let finished = git_captured(&validated, &["cat-file", "-p", &spec])
        .map_err(|e| e.message().to_string())?;
    if !finished.success {
        return Ok(None);
    }
    if finished.incomplete.is_some()
        || finished.stdout.len() > max_bytes
        || finished.stdout.contains(&0)
    {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&finished.stdout).into_owned()))
}

/// Reads a text file from the current worktree for live-turn context expansion.
/// Returns `Ok(None)` when absent, binary, non-regular, or larger than `max_bytes`.
pub fn read_worktree_file(
    repo: &Path,
    path: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    if !safe_relative_tree_path(path) {
        return Err("That path is not inside this worktree.".into());
    }
    let validated =
        validate_repo_git_safe(&repo.to_string_lossy()).map_err(|e| e.message().to_string())?;
    let full = validated.join(path);
    match read_regular_bounded(&full, max_bytes as u64) {
        Ok(Some(bytes)) if !bytes.contains(&0) => {
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        }
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Ok(None),
    }
}

fn capture_inner(
    repo: &Path,
    request: &CaptureRequest<'_>,
    cfg: &CaptureConfig,
) -> Result<CaptureResult, Stop> {
    let Some(head) = resolve_head(repo)? else {
        return Err(Stop::Skip(
            "no commit yet: the branch is unborn, so there is nothing to take a checkpoint on"
                .into(),
        ));
    };
    let line = resolve_line(repo)?;
    let (tree, omissions) = build_worktree_tree(repo, cfg, true)?;

    let own_prefix = format!("{TURN_REF_PREFIX}{}/", line.key);
    let tips = list_tips(repo, &own_prefix)?;
    if let Some(newest) = tips.last() {
        let (newest_tree, newest_parent) = commit_tree_and_parent(repo, &newest.oid)?;
        if newest_tree == tree && newest_parent.as_deref() == Some(head.as_str()) {
            let mut result = CaptureResult::bare(CaptureOutcome::Unchanged, request.event, None);
            result.reason = Some("the newest checkpoint already holds this tree".into());
            result.key = Some(line.key);
            result.id = Some(newest.stamp.clone());
            result.ref_name = Some(newest.ref_name.clone());
            result.commit = Some(newest.oid.clone());
            result.tree = Some(tree);
            result.head = Some(head);
            result.omissions = omissions;
            return Ok(result);
        }
    }

    let label = request.label.map(sanitize_label).unwrap_or_default();
    let session = sanitize_session(request.session_id);
    let mut message = format!("turn checkpoint ({})", request.event.as_str());
    if !label.is_empty() {
        message.push_str(": ");
        message.push_str(&label);
    }
    message.push_str(&format!(
        "\n\nGitPulse-Checkpoint: turn\nGitPulse-Event: {}\nGitPulse-Session: {session}\nGitPulse-Branch: {}\nGitPulse-Untracked: {}\n",
        request.event.as_str(),
        line.branch.as_deref().unwrap_or("detached"),
        omissions.trailer(),
    ));

    let mut commit_args: Vec<&str> = SNAPSHOT_IDENTITY_ARGS.to_vec();
    commit_args.extend(["commit-tree", &tree, "-p", &head, "-F", "-"]);
    let commit_run = git_captured_with_stdin(repo, &commit_args, message.as_bytes())
        .map_err(|e| Stop::Fail(e.message().to_string()))?;
    if !commit_run.success {
        return fail(format!(
            "git commit-tree failed: {}",
            stderr_text(&commit_run)
        ));
    }
    let commit = String::from_utf8_lossy(&commit_run.stdout)
        .trim()
        .to_string();
    validate_oid(&commit).map_err(|e| Stop::Fail(e.message().to_string()))?;

    // Stamps rise strictly within a key, so ids sort by age even if the clock
    // stepped back, and the create-only ref below cannot collide with our own.
    let floor = tips.last().map_or(0, |tip| tip.stamp_ms.saturating_add(1));
    let mut stamp_ms = cfg.now_ms.max(floor);
    let absent = absent_oid_for_len(head.len());
    let mut created = None;
    let mut last_error = String::new();
    for _ in 0..REF_CREATE_ATTEMPTS {
        let stamp = stamp_text(stamp_ms);
        let ref_name = ref_for(&line.key, &stamp);
        validate_ref_name(&ref_name).map_err(|e| Stop::Fail(e.message().to_string()))?;
        match create_ref_exclusive(repo, &ref_name, &commit, absent) {
            Ok(()) => {
                created = Some((stamp, ref_name));
                break;
            }
            Err(e) => {
                last_error = e;
                stamp_ms = stamp_ms.saturating_add(1);
            }
        }
    }
    let Some((stamp, ref_name)) = created else {
        return fail(format!(
            "could not create a checkpoint ref after {REF_CREATE_ATTEMPTS} attempts: {last_error}"
        ));
    };

    let (pruned, prune_error) = match prune(repo, &line.key, &ref_name, cfg) {
        Ok(count) => (count, None),
        Err(e) => (0, Some(e)),
    };

    let mut result = CaptureResult::bare(CaptureOutcome::Captured, request.event, None);
    result.key = Some(line.key);
    result.id = Some(stamp);
    result.ref_name = Some(ref_name);
    result.commit = Some(commit);
    result.tree = Some(tree);
    result.head = Some(head);
    result.omissions = omissions;
    result.pruned = pruned;
    result.prune_error = prune_error;
    Ok(result)
}

/// Creates `ref_name` at `oid` only if it does not exist (`absent` is Git's
/// all-zero expected old value), so a racing writer is never overwritten.
fn create_ref_exclusive(
    repo: &Path,
    ref_name: &str,
    oid: &str,
    absent: &str,
) -> Result<(), String> {
    let finished = run(repo, &["update-ref", ref_name, oid, absent])?;
    if finished.success {
        Ok(())
    } else {
        Err(stderr_text(&finished))
    }
}

/// Deletes checkpoints beyond `cfg.max_keep` for `key` (oldest first) and any
/// checkpoint of any key older than `cfg.expiry_secs`, never `keep_ref`.
/// Returns how many were deleted, or the first failure.
fn prune(repo: &Path, key: &str, keep_ref: &str, cfg: &CaptureConfig) -> Result<usize, String> {
    let tips = list_tips(repo, TURN_REF_PREFIX)?;
    let now_secs = cfg.now_ms / 1000;
    let mut removed = 0usize;
    let mut survivors: Vec<&Tip> = Vec::new();
    for tip in &tips {
        let expired = tip.ref_name != keep_ref
            && now_secs > tip.stamp_ms / 1000
            && now_secs - tip.stamp_ms / 1000 > cfg.expiry_secs;
        if expired {
            delete_tip(repo, tip)?;
            removed += 1;
        } else if tip.key == key {
            survivors.push(tip);
        }
    }
    let keep = cfg.max_keep.max(1);
    if survivors.len() > keep {
        let excess = survivors.len() - keep;
        for tip in survivors
            .into_iter()
            .filter(|tip| tip.ref_name != keep_ref)
            .take(excess)
        {
            delete_tip(repo, tip)?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn delete_tip(repo: &Path, tip: &Tip) -> Result<(), String> {
    let finished = run(repo, &["update-ref", "-d", &tip.ref_name, &tip.oid])?;
    if finished.success {
        Ok(())
    } else {
        Err(format!(
            "could not delete {}: {}",
            tip.ref_name,
            stderr_text(&finished)
        ))
    }
}

// ── list ──────────────────────────────────────────────────────────────────────

/// One checkpoint, as listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointSummary {
    /// The stamp; what `diff` takes.
    pub id: String,
    pub ref_name: String,
    pub commit: String,
    pub tree: String,
    /// The `HEAD` commit it was taken on.
    pub parent: Option<String>,
    /// Seconds since the epoch, from the stamp.
    pub created_at: i64,
    pub label: String,
    pub event: Option<String>,
    pub session_id: Option<String>,
    pub branch: Option<String>,
    /// Files changed against the previous checkpoint (the first, against its
    /// parent commit).
    pub files: usize,
    pub additions: u64,
    pub deletions: u64,
    /// False when the numstat was cut at its byte bound.
    pub stats_complete: bool,
    /// Repo-relative paths touched in this checkpoint (from `git diff --numstat`).
    #[serde(default)]
    pub file_paths: Vec<String>,
    pub omissions: Omissions,
}

/// A worktree's checkpoints, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointList {
    pub key: String,
    pub entries: Vec<TurnCheckpointSummary>,
    /// All checkpoints this worktree key holds.
    pub total: usize,
    /// True when more older checkpoints exist past this page.
    pub truncated: bool,
    pub has_more: bool,
    pub next_offset: usize,
}

struct Parsed {
    label: String,
    event: Option<String>,
    session_id: Option<String>,
    branch: Option<String>,
    omissions: Omissions,
}

fn parse_message(contents: &str) -> Parsed {
    let mut lines = contents.lines();
    let subject = lines.next().unwrap_or("");
    let label = subject
        .split_once("): ")
        .map(|(_, label)| label.to_string())
        .unwrap_or_default();
    let mut parsed = Parsed {
        label: label.chars().take(MAX_LABEL_CHARS).collect(),
        event: None,
        session_id: None,
        branch: None,
        omissions: Omissions::default(),
    };
    let mut in_body = false;
    for line in lines {
        if line.is_empty() {
            in_body = true;
            continue;
        }
        if !in_body {
            continue;
        }
        let Some((name, value)) = line.split_once(": ") else {
            continue;
        };
        let value = value.trim();
        match name {
            "GitPulse-Event" if parsed.event.is_none() => {
                parsed.event = TurnEvent::parse(value).map(|e| e.as_str().to_string());
            }
            "GitPulse-Session" if parsed.session_id.is_none() => {
                parsed.session_id = Some(value.chars().take(MAX_SESSION_CHARS).collect());
            }
            "GitPulse-Branch" if parsed.branch.is_none() => {
                parsed.branch = Some(value.chars().take(256).collect());
            }
            "GitPulse-Untracked" => parsed.omissions = Omissions::from_trailer(value),
            _ => {}
        }
    }
    parsed
}

struct NumstatRow {
    old_path: Option<String>,
    path: String,
    additions: u64,
    deletions: u64,
    binary: bool,
}

fn parse_numstat_z(text: &str) -> Vec<NumstatRow> {
    let mut rows = Vec::new();
    // Git terminates every `-z` record with NUL; discard any trailing bytes
    // after the last NUL so capped output cannot produce phantom partial paths.
    let Some((complete, _)) = text.rsplit_once('\0') else {
        return rows;
    };
    let mut tokens = complete.split('\0');
    while let Some(head) = tokens.next() {
        let head = head.trim_start_matches('\n');
        let mut fields = head.splitn(3, '\t');
        let Some(add_s) = fields.next() else {
            continue;
        };
        let Some(del_s) = fields.next() else {
            continue;
        };
        let path_field = fields.next().unwrap_or("");
        let binary = add_s == "-" && del_s == "-";
        let additions = add_s.parse::<u64>().unwrap_or(0);
        let deletions = del_s.parse::<u64>().unwrap_or(0);
        let (old_path, path) = if path_field.is_empty() {
            match (tokens.next(), tokens.next()) {
                (Some(old), Some(new)) if !old.is_empty() && !new.is_empty() => {
                    (Some(old.to_string()), new.to_string())
                }
                _ => continue,
            }
        } else {
            (None, path_field.to_string())
        };
        rows.push(NumstatRow {
            old_path,
            path,
            additions,
            deletions,
            binary,
        });
    }
    rows
}

fn parse_name_status_z(text: &str) -> Vec<(String, Option<String>, String)> {
    let mut out = Vec::new();
    let Some((complete, _)) = text.rsplit_once('\0') else {
        return out;
    };
    let mut tokens = complete.split('\0');
    while let Some(raw_status) = tokens.next() {
        let raw_status = raw_status.trim_start_matches('\n');
        if raw_status.is_empty() {
            continue;
        }
        let code = raw_status.chars().next().unwrap_or('M');
        let (status, old_path, path) = match code {
            'R' | 'C' => {
                let Some(old) = tokens.next().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(new) = tokens.next().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let label = if code == 'R' { "renamed" } else { "copied" };
                (label, Some(old.to_string()), new.to_string())
            }
            _ => {
                let Some(path) = tokens.next().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let label = match code {
                    'A' => "added",
                    'D' => "deleted",
                    'T' => "typechange",
                    _ => "modified",
                };
                (label, None, path.to_string())
            }
        };
        out.push((status.to_string(), old_path, path));
    }
    out
}

/// Maximum touched file paths kept per listed checkpoint summary.
const MAX_NUMSTAT_PATHS: usize = 200;

/// `(files, additions, deletions, complete, file_paths)` of
/// `git diff --numstat -z -M base head`.
fn numstat(
    repo: &Path,
    base: &str,
    to: &str,
) -> Result<(usize, u64, u64, bool, Vec<String>), String> {
    let (text, incomplete) = git_text_capped(
        repo,
        &[
            "diff",
            "--numstat",
            "-z",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            base,
            to,
            "--",
        ],
        MAX_STAT_BYTES,
    )
    .map_err(|e| e.message().to_string())?;
    let rows = parse_numstat_z(&text);
    let files = rows.len();
    let additions = rows.iter().map(|r| r.additions).sum();
    let deletions = rows.iter().map(|r| r.deletions).sum();
    let file_paths = rows
        .iter()
        .map(|r| r.path.trim())
        .filter(|p| !p.is_empty())
        .take(MAX_NUMSTAT_PATHS)
        .map(str::to_string)
        .collect();
    Ok((
        files,
        additions,
        deletions,
        incomplete.is_none(),
        file_paths,
    ))
}

/// Lists up to `limit` of this worktree's checkpoints, newest first.
pub fn list_turn_checkpoints(repo_path: &str, limit: usize) -> Result<TurnCheckpointList, String> {
    list_turn_checkpoints_window(repo_path, limit, 0, |_| None)
}

/// Lists one offset-paginated page of this worktree's checkpoints, newest first.
pub fn list_turn_checkpoints_page(
    repo_path: &str,
    limit: usize,
    offset: usize,
) -> Result<TurnCheckpointList, String> {
    list_turn_checkpoints_window(repo_path, limit, offset, |_| None)
}

/// Lists up to `limit` of this worktree's checkpoints newer than the per-line
/// millisecond watermark returned by `after_stamp_for_key`, newest first.
///
/// Keying the watermark by the resolved worktree line (`line.key`) lets callers
/// such as FTS5 provenance sync skip already-indexed checkpoints without
/// spawning `git cat-file` or `git diff --numstat` subprocesses, while still
/// keeping each returned checkpoint's true predecessor in the full `limit`
/// window as its `numstat` baseline and isolating watermarks across branch
/// switches.
pub fn list_turn_checkpoints_since_by_key<F>(
    repo_path: &str,
    limit: usize,
    after_stamp_for_key: F,
) -> Result<TurnCheckpointList, String>
where
    F: FnOnce(&str) -> Option<u64>,
{
    list_turn_checkpoints_window(repo_path, limit, 0, after_stamp_for_key)
}

/// Shared body of the list entry points: skips `offset` checkpoints, then
/// lists up to `limit`, stopping at the optional per-line watermark.
fn list_turn_checkpoints_window<F>(
    repo_path: &str,
    limit: usize,
    offset: usize,
    after_stamp_for_key: F,
) -> Result<TurnCheckpointList, String>
where
    F: FnOnce(&str) -> Option<u64>,
{
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    let line = resolve_line(&repo)?;
    let prefix = format!("{TURN_REF_PREFIX}{}/", line.key);
    let tips = list_tips(&repo, &prefix)?;
    let total = tips.len();
    let limit = limit.clamp(1, MAX_LIST_LIMIT);
    let after_stamp_ms = after_stamp_for_key(&line.key);
    // Newest first; one more than `limit` so the last listed has a baseline.
    let window: Vec<&Tip> = tips.iter().rev().skip(offset).take(limit + 1).collect();
    let mut entries = Vec::new();
    for (position, tip) in window.iter().take(limit).enumerate() {
        if let Some(after) = after_stamp_ms {
            if tip.stamp_ms <= after {
                break;
            }
        }
        let contents = run_ok(&repo, &["cat-file", "commit", &tip.oid])?;
        let body = contents.split_once("\n\n").map_or("", |(_, body)| body);
        let parsed = parse_message(body);
        let (tree, parent) = parse_commit_tree_and_parent(&tip.oid, &contents)?;
        let base = match window.get(position + 1) {
            Some(previous) => previous.oid.clone(),
            None => match &parent {
                Some(parent) => parent.clone(),
                None => run_ok(&repo, &["hash-object", "-t", "tree", "--stdin"])
                    .map_err(|_| "a checkpoint has no parent to compare with".to_string())?,
            },
        };
        let (files, additions, deletions, stats_complete, file_paths) =
            numstat(&repo, &base, &tip.oid).unwrap_or((0, 0, 0, false, Vec::new()));
        entries.push(TurnCheckpointSummary {
            id: tip.stamp.clone(),
            ref_name: tip.ref_name.clone(),
            commit: tip.oid.clone(),
            tree,
            parent,
            created_at: i64::try_from(tip.stamp_ms / 1000).unwrap_or(i64::MAX),
            label: parsed.label,
            event: parsed.event,
            session_id: parsed.session_id,
            branch: parsed.branch,
            files,
            additions,
            deletions,
            stats_complete,
            file_paths,
            omissions: parsed.omissions,
        });
    }
    let next_offset = offset.min(total).saturating_add(entries.len());
    let has_more = next_offset < total;
    Ok(TurnCheckpointList {
        key: line.key,
        truncated: has_more,
        has_more,
        next_offset,
        entries,
        total,
    })
}

// ── diff ──────────────────────────────────────────────────────────────────────

/// The patch of one checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointDiff {
    pub id: String,
    /// The checkpoint compared against, or `None` for its parent commit.
    pub against: Option<String>,
    pub base_commit: String,
    pub commit: String,
    pub patch: String,
    /// True when the patch was cut at [`MAX_DIFF_BYTES`].
    pub truncated: bool,
    /// True when a credential shape in the patch was redacted.
    pub redacted: bool,
}

fn resolve_checkpoint(repo: &Path, key: &str, id: &str) -> Result<String, String> {
    if !valid_stamp(id) {
        return Err("a checkpoint id is the digits of its stamp".into());
    }
    let stamp = stamp_text(id.parse::<u64>().map_err(|_| "the id is not a number")?);
    let ref_name = ref_for(key, &stamp);
    validate_ref_name(&ref_name).map_err(|e| e.message().to_string())?;
    let finished = run(
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("{ref_name}^{{commit}}"),
        ],
    )?;
    if !finished.success {
        return Err(format!("this worktree has no checkpoint {id}"));
    }
    let oid = String::from_utf8_lossy(&finished.stdout).trim().to_string();
    validate_oid(&oid).map_err(|e| e.message().to_string())?;
    Ok(oid)
}

/// One file changed in a turn checkpoint diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointFileEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

/// The changed files of one checkpoint relative to `against` (or its parent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointFileList {
    pub id: String,
    pub against: Option<String>,
    pub base_commit: String,
    pub commit: String,
    pub files: Vec<TurnCheckpointFileEntry>,
    pub truncated: bool,
}

fn resolve_diff_pair(
    repo: &Path,
    id: &str,
    against: Option<&str>,
) -> Result<(String, String), String> {
    let line = resolve_line(repo)?;
    let commit = resolve_checkpoint(repo, &line.key, id)?;
    let base = match against {
        Some(other) => resolve_checkpoint(repo, &line.key, other)?,
        None => commit_tree_and_parent(repo, &commit)?
            .1
            .ok_or("the checkpoint has no parent commit to compare with")?,
    };
    Ok((base, commit))
}

fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

/// Lists all files changed between `against` (or the checkpoint's parent commit)
/// and checkpoint `id`, with `-M` rename detection.
pub fn list_turn_checkpoint_files(
    repo_path: &str,
    id: &str,
    against: Option<&str>,
) -> Result<TurnCheckpointFileList, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    let (base, commit) = resolve_diff_pair(&repo, id, against)?;
    let (numstat_text, numstat_cut) = git_text_capped(
        &repo,
        &[
            "diff",
            "--numstat",
            "-z",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            &base,
            &commit,
            "--",
        ],
        MAX_STAT_BYTES,
    )
    .map_err(|e| e.message().to_string())?;
    let (status_text, status_cut) = git_text_capped(
        &repo,
        &[
            "diff",
            "--name-status",
            "-z",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            &base,
            &commit,
            "--",
        ],
        MAX_STAT_BYTES,
    )
    .map_err(|e| e.message().to_string())?;

    let mut status_by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    for (status, old_path, path) in parse_name_status_z(&status_text) {
        status_by_path.insert(path, (status, old_path));
    }

    let files = parse_numstat_z(&numstat_text)
        .into_iter()
        .map(|row| {
            let (status, status_old_path) = status_by_path.remove(&row.path).unwrap_or_else(|| {
                let fallback = if row.old_path.is_some() {
                    "renamed".to_string()
                } else {
                    "modified".to_string()
                };
                (fallback, None)
            });
            TurnCheckpointFileEntry {
                path: row.path,
                old_path: row.old_path.or(status_old_path),
                status,
                additions: row.additions,
                deletions: row.deletions,
                binary: row.binary,
            }
        })
        .collect();

    Ok(TurnCheckpointFileList {
        id: id.to_string(),
        against: against.map(str::to_string),
        base_commit: base,
        commit,
        files,
        truncated: numstat_cut.is_some() || status_cut.is_some(),
    })
}

/// The patch from `against` (or the checkpoint's parent commit) to the
/// checkpoint `id`, bounded, with external diff drivers and textconv off.
pub fn diff_turn_checkpoint(
    repo_path: &str,
    id: &str,
    against: Option<&str>,
) -> Result<TurnCheckpointDiff, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    let (base, commit) = resolve_diff_pair(&repo, id, against)?;
    let (patch, incomplete) = git_text_capped(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-M",
            &base,
            &commit,
            "--",
        ],
        MAX_DIFF_BYTES,
    )
    .map_err(|e| e.message().to_string())?;
    let redacted_patch = crate::ledger::redact::text(&patch);
    Ok(TurnCheckpointDiff {
        id: id.to_string(),
        against: against.map(str::to_string),
        base_commit: base,
        commit,
        redacted: redacted_patch != patch,
        patch: redacted_patch,
        truncated: incomplete.is_some(),
    })
}

fn find_rename_source(repo: &Path, base: &str, commit: &str, file_path: &str) -> Option<String> {
    let (text, _) = git_text_capped(
        repo,
        &[
            "diff",
            "--name-status",
            "-z",
            "-M",
            "--diff-filter=R",
            "--no-ext-diff",
            "--no-textconv",
            base,
            commit,
            "--",
        ],
        MAX_STAT_BYTES,
    )
    .ok()?;
    parse_name_status_z(&text)
        .into_iter()
        .find_map(|(_, old_path, path)| (path == file_path).then_some(old_path).flatten())
}

/// The patch for a single file from `against` (or the checkpoint's parent commit)
/// to checkpoint `id`, bounded by [`MAX_DIFF_BYTES`], rename-aware (`-M`), and
/// redacted via [`dc_redact::redact_secrets`].
pub fn diff_turn_checkpoint_file(
    repo_path: &str,
    id: &str,
    against: Option<&str>,
    file_path: &str,
    old_path: Option<&str>,
) -> Result<TurnCheckpointDiff, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    let _ = sandbox_join(&repo, file_path)?;
    if let Some(old) = old_path {
        let _ = sandbox_join(&repo, old)?;
    }
    let (base, commit) = resolve_diff_pair(&repo, id, against)?;

    let run_file_diff = |paths: &[String]| -> Result<(String, bool), String> {
        let mut args: Vec<&str> = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-M",
            &base,
            &commit,
            "--",
        ];
        for spec in paths {
            args.push(spec.as_str());
        }
        let (text, incomplete) =
            git_text_capped(&repo, &args, MAX_DIFF_BYTES).map_err(|e| e.message().to_string())?;
        Ok((text, incomplete.is_some()))
    };

    let mut pathspecs = Vec::with_capacity(2);
    if let Some(old) = old_path.filter(|s| *s != file_path) {
        pathspecs.push(literal_pathspec(old));
    }
    pathspecs.push(literal_pathspec(file_path));

    let (mut patch, mut truncated) = run_file_diff(&pathspecs)?;

    // If the caller omitted `old_path` and git reported a new file, check if
    // it was actually renamed from an earlier path so `-M` can pair it.
    if old_path.is_none() && patch.contains("\nnew file mode ") {
        if let Some(discovered_old) = find_rename_source(&repo, &base, &commit, file_path) {
            if discovered_old != file_path && sandbox_join(&repo, &discovered_old).is_ok() {
                let paired_specs = vec![
                    literal_pathspec(&discovered_old),
                    literal_pathspec(file_path),
                ];
                if let Ok((paired_patch, paired_truncated)) = run_file_diff(&paired_specs) {
                    patch = paired_patch;
                    truncated = paired_truncated;
                }
            }
        }
    }

    // Drop any incomplete trailing line when capped at MAX_DIFF_BYTES so a
    // secret straddling the cutoff cannot leak an unredacted prefix fragment.
    if truncated {
        if let Some(last_nl) = patch.rfind('\n') {
            patch.truncate(last_nl + 1);
        } else {
            patch.clear();
        }
    }

    let redacted_patch = dc_redact::redact_secrets(&patch);
    Ok(TurnCheckpointDiff {
        id: id.to_string(),
        against: against.map(str::to_string),
        base_commit: base,
        commit,
        redacted: redacted_patch != patch,
        patch: redacted_patch,
        truncated,
    })
}

// ── restore ───────────────────────────────────────────────────────────────────

/// One file that differs between the live worktree and a checkpoint tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointPreviewFile {
    pub path: String,
    /// `"modified"`, `"added"`, or `"deleted"` (from live worktree toward checkpoint).
    pub status: String,
}

/// Strictly read-only preview of what restoring `checkpoint_ref` into a
/// worktree will touch, before any Git mutation or op snapshot occurs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointRestorePreview {
    pub checkpoint_ref: String,
    pub commit: String,
    pub tree: String,
    pub branch: Option<String>,
    pub dirty: bool,
    pub parked_op: Option<String>,
    pub tracked_to_revert: Vec<TurnCheckpointPreviewFile>,
    pub tracked_revert_count: usize,
    pub overwritten_files: Vec<String>,
    pub overwritten_count: usize,
    pub omissions: Omissions,
    pub truncated: bool,
}

/// Result of restoring a worktree's tracked tree to a turn checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointRestore {
    pub checkpoint_ref: String,
    pub commit: String,
    pub tree: String,
    pub branch: Option<String>,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub op_snapshot_ref: String,
    pub op_snapshot_seq: u64,
    pub forced: bool,
}

/// Result of restoring selected repository-relative paths from a turn checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointFilesRestore {
    pub checkpoint_ref: String,
    pub commit: String,
    pub tree: String,
    pub branch: Option<String>,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub op_snapshot_ref: String,
    pub op_snapshot_seq: u64,
    pub forced: bool,
    pub restored_paths: Vec<String>,
}

fn validate_turn_checkpoint_ref(checkpoint_ref: &str) -> Result<(), String> {
    if checkpoint_ref.len() > MAX_REFERENCE_NAME_LENGTH {
        return Err(format!(
            "checkpoint ref exceeds {MAX_REFERENCE_NAME_LENGTH} bytes"
        ));
    }
    if !checkpoint_ref.starts_with(TURN_REF_PREFIX) || checkpoint_ref.len() <= TURN_REF_PREFIX.len()
    {
        return Err(format!(
            "checkpoint ref must begin strictly with {TURN_REF_PREFIX}"
        ));
    }
    validate_ref_name(checkpoint_ref).map_err(|e| e.message().to_string())?;
    let suffix = &checkpoint_ref[TURN_REF_PREFIX.len()..];
    if suffix == "refs"
        || suffix.starts_with("refs/")
        || suffix.starts_with("heads/")
        || suffix.starts_with("tags/")
        || suffix.starts_with("remotes/")
    {
        return Err("checkpoint ref cannot contain a DWIM decoy prefix".into());
    }
    Ok(())
}

fn resolve_exact_turn_ref(repo: &Path, checkpoint_ref: &str) -> Result<String, String> {
    let finished = run(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            checkpoint_ref,
        ],
    )?;
    if !finished.success {
        return Err(format!(
            "git for-each-ref failed: {}",
            stderr_text(&finished)
        ));
    }
    let out = String::from_utf8_lossy(&finished.stdout);
    let mut found: Option<String> = None;
    for line in out.lines() {
        let Some((ref_name, oid)) = line.split_once('\0') else {
            continue;
        };
        if ref_name == checkpoint_ref {
            validate_oid(oid).map_err(|e| e.message().to_string())?;
            if !is_full_oid(oid) {
                return Err(format!(
                    "checkpoint ref {checkpoint_ref} resolved to non-full OID {oid}"
                ));
            }
            if found.replace(oid.to_string()).is_some() {
                return Err(format!(
                    "checkpoint ref {checkpoint_ref} matched multiple refs"
                ));
            }
        }
    }
    found.ok_or_else(|| format!("checkpoint ref {checkpoint_ref} does not exist"))
}

fn working_tree_has_user_changes(worktree: &Path) -> Result<bool, String> {
    let finished = run(worktree, &["status", "--porcelain=v1", "-z"])?;
    if !finished.success {
        return Err(format!("git status failed: {}", stderr_text(&finished)));
    }
    let raw = String::from_utf8_lossy(&finished.stdout);
    for entry in raw.split('\0') {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let path = &entry[3..];
        if status == "??"
            && (path == ".devcouncil"
                || path.starts_with(".devcouncil/")
                || path == ".devmap"
                || path.starts_with(".devmap/"))
        {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

fn ensure_no_parked_op(worktree: &Path) -> Result<(), String> {
    if let Some(parked) =
        crate::engine::repo_op::detect_kind(worktree).map_err(|e| e.message().to_string())?
    {
        return Err(format!(
            "cannot restore checkpoint while a {} is in progress; finish or abort it first",
            parked.label()
        ));
    }
    Ok(())
}

fn read_commit_message(repo: &Path, commit: &str) -> Result<String, String> {
    let (body, _) = git_text_capped(repo, &["show", "-s", "--format=%B", commit], 32 * 1024)
        .map_err(|e| e.message().to_string())?;
    Ok(body)
}

/// Computes a strictly read-only preview of restoring `checkpoint_ref` into
/// `worktree_path`, using the same repo validation and bounded Git calls as
/// [`diff_turn_checkpoint`]. Never mutates Git state or creates an op snapshot.
pub fn preview_turn_checkpoint_restore(
    repo: &Path,
    worktree_path: &Path,
    checkpoint_ref: &str,
) -> Result<TurnCheckpointRestorePreview, String> {
    validate_turn_checkpoint_ref(checkpoint_ref)?;

    let repo_str = repo
        .to_str()
        .ok_or_else(|| "repository path is not valid UTF-8".to_string())?;
    let wt_str = worktree_path
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
    let repo_canon = validate_repo_git_safe(repo_str).map_err(|e| e.message().to_string())?;
    let wt_canon = validate_repo_git_safe(wt_str).map_err(|e| e.message().to_string())?;
    if !wt_canon.join(".git").exists() {
        return Err("cannot restore checkpoint into a bare repository".into());
    }
    let repo_common = resolve_git_common_dir(&repo_canon).map_err(|e| e.message().to_string())?;
    let wt_common = resolve_git_common_dir(&wt_canon).map_err(|e| e.message().to_string())?;
    if repo_common != wt_common {
        return Err("worktree does not belong to the specified repository".into());
    }

    let commit = resolve_exact_turn_ref(&repo_canon, checkpoint_ref)?;
    let (tree, _) = commit_tree_and_parent(&repo_canon, &commit)?;
    validate_oid(&tree).map_err(|e| e.message().to_string())?;

    let branch = resolve_branch(&wt_canon)?;
    let parked_op = crate::engine::repo_op::detect_kind(&wt_canon)
        .map_err(|e| e.message().to_string())?
        .map(|kind| kind.label().to_string());
    let omissions = read_commit_message(&repo_canon, &commit)
        .map(|msg| parse_message(&msg).omissions)
        .unwrap_or_default();

    // Compare the checkpoint commit directly against the live working tree.
    // `git diff <commit>` reports changes from `<commit>` -> working tree:
    //   - `A` in diff means the file exists in working tree but not in checkpoint -> restoring deletes it (`deleted`)
    //   - `D` in diff means the file exists in checkpoint but not in working tree -> restoring adds it (`added`)
    //   - `M`/`T` means content/type differs -> restoring modifies it (`modified`)
    let (diff_raw, diff_incomplete) = git_text_capped(
        &wt_canon,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            &commit,
            "--",
        ],
        MAX_DIFF_BYTES,
    )
    .map_err(|e| e.message().to_string())?;

    let mut tracked_to_revert = Vec::new();
    let mut tracked_revert_count = 0usize;
    let mut truncated = diff_incomplete.is_some();

    let mut parts = diff_raw.split('\0');
    while let Some(code) = parts.next() {
        if code.is_empty() {
            continue;
        }
        let Some(path) = parts.next() else {
            break;
        };
        if path.is_empty() {
            continue;
        }
        tracked_revert_count += 1;
        if tracked_to_revert.len() < MAX_PREVIEW_FILES {
            let status = match code.as_bytes().first().copied() {
                Some(b'A') => "deleted",
                Some(b'D') => "added",
                _ => "modified",
            };
            tracked_to_revert.push(TurnCheckpointPreviewFile {
                path: path.to_string(),
                status: status.to_string(),
            });
        } else {
            truncated = true;
        }
    }

    // Inspect uncommitted working tree / index changes using the same ignore
    // rules as `working_tree_has_user_changes`.
    let status_out = run(&wt_canon, &["status", "--porcelain=v1", "-z"])?;
    if !status_out.success {
        return Err(format!("git status failed: {}", stderr_text(&status_out)));
    }
    let status_raw = String::from_utf8_lossy(&status_out.stdout);
    let mut dirty = false;
    let mut dirty_tracked = Vec::new();
    let mut dirty_untracked = Vec::new();

    let mut status_parts = status_raw.split('\0');
    while let Some(entry) = status_parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        let path = &entry[3..];
        // Rename/copy entries in porcelain -z emit the original path in the next NUL record.
        if code.contains('R') || code.contains('C') {
            let _ = status_parts.next();
        }
        if code == "??" {
            if path == ".devcouncil"
                || path.starts_with(".devcouncil/")
                || path == ".devmap"
                || path.starts_with(".devmap/")
            {
                continue;
            }
            dirty = true;
            dirty_untracked.push(path.to_string());
        } else {
            dirty = true;
            dirty_tracked.push(path.to_string());
        }
    }

    // Untracked files are only overwritten if the checkpoint tree contains that
    // exact path; tracked dirty files are always reset by `read-tree --reset -u`.
    let mut overwritten_all = dirty_tracked;
    if !dirty_untracked.is_empty() {
        let (tree_paths_raw, tree_incomplete) = git_text_capped(
            &repo_canon,
            &["ls-tree", "-r", "--name-only", "-z", &tree],
            MAX_DIFF_BYTES,
        )
        .map_err(|e| e.message().to_string())?;
        if tree_incomplete.is_some() {
            truncated = true;
        }
        let tree_paths: HashSet<&str> = tree_paths_raw
            .split('\0')
            .filter(|p| !p.is_empty())
            .collect();
        for path in dirty_untracked {
            if tree_paths.contains(path.as_str()) {
                overwritten_all.push(path);
            }
        }
    }
    overwritten_all.sort();
    overwritten_all.dedup();
    let overwritten_count = overwritten_all.len();
    if overwritten_count > MAX_PREVIEW_FILES {
        truncated = true;
    }
    let overwritten_files = overwritten_all
        .into_iter()
        .take(MAX_PREVIEW_FILES)
        .collect();

    Ok(TurnCheckpointRestorePreview {
        checkpoint_ref: checkpoint_ref.to_string(),
        commit,
        tree,
        branch,
        dirty,
        parked_op,
        tracked_to_revert,
        tracked_revert_count,
        overwritten_files,
        overwritten_count,
        omissions,
        truncated,
    })
}

/// Restores `worktree_path`'s tracked tree and index to `checkpoint_ref` while
/// keeping `HEAD` attached to its branch.
///
/// Refuses non-`refs/gitpulse/turns/` refs, parked multi-step operations, and
/// dirty worktrees unless `force == true`. Records a pre-restore op snapshot
/// under `refs/gitpulse/ops/*` before mutating so the restore is undoable.
pub fn restore_turn_checkpoint(
    repo: &Path,
    worktree_path: &Path,
    checkpoint_ref: &str,
    force: bool,
) -> Result<TurnCheckpointRestore, String> {
    validate_turn_checkpoint_ref(checkpoint_ref)?;

    let repo_str = repo
        .to_str()
        .ok_or_else(|| "repository path is not valid UTF-8".to_string())?;
    let wt_str = worktree_path
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
    let repo_canon = validate_repo(repo_str).map_err(|e| e.message().to_string())?;
    let wt_canon = validate_repo(wt_str).map_err(|e| e.message().to_string())?;
    if !wt_canon.join(".git").exists() {
        return Err("cannot restore checkpoint into a bare repository".into());
    }
    let repo_common = resolve_git_common_dir(&repo_canon).map_err(|e| e.message().to_string())?;
    let wt_common = resolve_git_common_dir(&wt_canon).map_err(|e| e.message().to_string())?;
    if repo_common != wt_common {
        return Err("worktree does not belong to the specified repository".into());
    }

    // Preflight checks before recording an op snapshot so refused calls do not
    // pollute `refs/gitpulse/ops/*`.
    let _ = resolve_exact_turn_ref(&repo_canon, checkpoint_ref)?;
    ensure_no_parked_op(&wt_canon)?;
    if !force && working_tree_has_user_changes(&wt_canon)? {
        return Err(
            "working tree has uncommitted changes; pass force=true to overwrite them".into(),
        );
    }

    // `record_op_snapshot_with_limits` acquires `repo_mutation_lock` itself, so
    // record the pre-restore snapshot before taking our own guard, then re-verify
    // invariants under the guard.
    let wt_canon_str = wt_canon
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
    let op_snapshot = GitWriter::record_op_snapshot_with_limits(
        wt_canon_str,
        "turn_checkpoint.restore",
        None,
        None,
        crate::ledger::ids::now_millis(),
        MAX_OPS,
        OP_EXPIRY_SECS,
    )
    .map_err(|e| e.message().to_string())?;

    let lock = repo_mutation_lock(&repo_canon);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    ensure_no_parked_op(&wt_canon)?;
    if !force && working_tree_has_user_changes(&wt_canon)? {
        return Err(
            "working tree became dirty before restore; pass force=true to overwrite".into(),
        );
    }
    let commit = resolve_exact_turn_ref(&repo_canon, checkpoint_ref)?;
    let (tree, _) = commit_tree_and_parent(&repo_canon, &commit)?;
    validate_oid(&tree).map_err(|e| e.message().to_string())?;

    let branch_before = resolve_branch(&wt_canon)?;
    let head_before = resolve_head(&wt_canon)?;

    run_ok(&wt_canon, &["read-tree", "--reset", "-u", &tree])?;

    let branch_after = resolve_branch(&wt_canon)?;
    let head_after = resolve_head(&wt_canon)?;
    if branch_after != branch_before {
        return Err(format!(
            "HEAD branch attachment changed unexpectedly during restore ({branch_before:?} -> {branch_after:?})"
        ));
    }

    Ok(TurnCheckpointRestore {
        checkpoint_ref: checkpoint_ref.to_string(),
        commit,
        tree,
        branch: branch_after,
        head_before,
        head_after,
        op_snapshot_ref: op_snapshot.op_ref,
        op_snapshot_seq: op_snapshot.seq,
        forced: force,
    })
}

/// Validates a single repository-relative path for selective restore, rejecting
/// absolute paths, `..` traversal, `.git` internals, backslashes, control bytes,
/// and symlinks whose target escapes `worktree_canon`.
fn validate_restore_rel_path(worktree_canon: &Path, raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("restore path cannot be empty".into());
    }
    if raw.len() > 4096 {
        return Err("restore path exceeds 4096 bytes".into());
    }
    if raw.chars().any(char::is_control) || raw.contains('\\') {
        return Err(format!("invalid restore path: {raw:?}"));
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(format!(
            "restore path must be a relative file path: {raw:?}"
        ));
    }

    let rel = Path::new(raw);
    let mut components = Vec::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(part) => {
                let Some(s) = part.to_str() else {
                    return Err(format!("restore path is not valid UTF-8: {raw:?}"));
                };
                if s.is_empty() {
                    return Err(format!("invalid empty path segment in {raw:?}"));
                }
                components.push(s);
            }
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_)
            | std::path::Component::CurDir => {
                return Err(format!(
                    "restore path escapes or normalizes outside repository root: {raw:?}"
                ));
            }
        }
    }
    if components.is_empty() {
        return Err("restore path cannot be empty".into());
    }
    if components[0].eq_ignore_ascii_case(".git") {
        return Err(format!(
            "cannot restore files inside .git metadata directory: {raw:?}"
        ));
    }

    // Verify no existing ancestor or target symlink resolves outside `worktree_canon`.
    let mut cursor = worktree_canon.to_path_buf();
    for part in &components {
        cursor.push(part);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = std::fs::canonicalize(&cursor).map_err(|_| {
                        format!("restore path symlink target cannot be verified: {raw:?}")
                    })?;
                    if !resolved.starts_with(worktree_canon) {
                        return Err(format!(
                            "restore path escapes repository worktree via symlink: {raw:?}"
                        ));
                    }
                } else {
                    let resolved = std::fs::canonicalize(&cursor)
                        .map_err(|e| format!("failed to verify restore path {raw:?}: {e}"))?;
                    if !resolved.starts_with(worktree_canon) {
                        return Err(format!(
                            "restore path resolves outside repository worktree: {raw:?}"
                        ));
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(format!("failed to inspect restore path {raw:?}: {err}"));
            }
        }
    }

    Ok(components.join("/"))
}

fn path_exists_in_tree(repo: &Path, tree: &str, rel_path: &str) -> Result<bool, String> {
    let finished = run(repo, &["ls-tree", "-z", tree, "--", rel_path])?;
    if !finished.success {
        return Err(format!("git ls-tree failed: {}", stderr_text(&finished)));
    }
    Ok(!finished.stdout.is_empty())
}

fn path_exists_in_index(worktree: &Path, rel_path: &str) -> Result<bool, String> {
    let finished = run(worktree, &["ls-files", "--error-unmatch", "--", rel_path])?;
    Ok(finished.success)
}

/// Restores only the selected repository-relative `paths` from `checkpoint_ref`
/// into `worktree_path` (updating index and working tree) while keeping `HEAD`
/// attached to its branch and leaving all other files untouched.
///
/// Validates every path against `worktree_path` boundaries and records a
/// pre-restore op snapshot under `refs/gitpulse/ops/*` before mutating.
pub fn restore_turn_checkpoint_files(
    repo: &Path,
    worktree_path: &Path,
    checkpoint_ref: &str,
    paths: &[String],
    force: bool,
) -> Result<TurnCheckpointFilesRestore, String> {
    validate_turn_checkpoint_ref(checkpoint_ref)?;
    if paths.is_empty() {
        return Err("select at least one file to restore".into());
    }

    let repo_str = repo
        .to_str()
        .ok_or_else(|| "repository path is not valid UTF-8".to_string())?;
    let wt_str = worktree_path
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
    let repo_canon = validate_repo(repo_str).map_err(|e| e.message().to_string())?;
    let wt_canon = validate_repo(wt_str).map_err(|e| e.message().to_string())?;
    if !wt_canon.join(".git").exists() {
        return Err("cannot restore checkpoint into a bare repository".into());
    }
    let repo_common = resolve_git_common_dir(&repo_canon).map_err(|e| e.message().to_string())?;
    let wt_common = resolve_git_common_dir(&wt_canon).map_err(|e| e.message().to_string())?;
    if repo_common != wt_common {
        return Err("worktree does not belong to the specified repository".into());
    }

    let mut clean_paths: Vec<String> = Vec::with_capacity(paths.len());
    let mut seen = std::collections::HashSet::new();
    for raw in paths {
        let validated = validate_restore_rel_path(&wt_canon, raw)?;
        if seen.insert(validated.clone()) {
            clean_paths.push(validated);
        }
    }

    // Preflight checks before recording an op snapshot.
    let preflight_commit = resolve_exact_turn_ref(&repo_canon, checkpoint_ref)?;
    let (preflight_tree, _) = commit_tree_and_parent(&repo_canon, &preflight_commit)?;
    validate_oid(&preflight_tree).map_err(|e| e.message().to_string())?;
    ensure_no_parked_op(&wt_canon)?;
    if !force && working_tree_has_user_changes(&wt_canon)? {
        return Err(
            "working tree has uncommitted changes; pass force=true to overwrite them".into(),
        );
    }
    for rel in &clean_paths {
        let in_tree = path_exists_in_tree(&repo_canon, &preflight_tree, rel)?;
        if !in_tree {
            let in_index = path_exists_in_index(&wt_canon, rel)?;
            let on_disk = wt_canon.join(rel).symlink_metadata().is_ok();
            if !in_index && !on_disk {
                return Err(format!(
                    "path '{rel}' does not exist in checkpoint or working tree"
                ));
            }
        }
    }

    let wt_canon_str = wt_canon
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
    let op_snapshot = GitWriter::record_op_snapshot_with_limits(
        wt_canon_str,
        "turn_checkpoint.restore_files",
        None,
        None,
        crate::ledger::ids::now_millis(),
        MAX_OPS,
        OP_EXPIRY_SECS,
    )
    .map_err(|e| e.message().to_string())?;

    let lock = repo_mutation_lock(&repo_canon);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    ensure_no_parked_op(&wt_canon)?;
    if !force && working_tree_has_user_changes(&wt_canon)? {
        return Err(
            "working tree became dirty before restore; pass force=true to overwrite".into(),
        );
    }
    let commit = resolve_exact_turn_ref(&repo_canon, checkpoint_ref)?;
    let (tree, _) = commit_tree_and_parent(&repo_canon, &commit)?;
    validate_oid(&tree).map_err(|e| e.message().to_string())?;

    let branch_before = resolve_branch(&wt_canon)?;
    let head_before = resolve_head(&wt_canon)?;

    let mut checkout_paths: Vec<String> = Vec::new();
    let mut remove_paths: Vec<String> = Vec::new();
    for rel in &clean_paths {
        if path_exists_in_tree(&repo_canon, &tree, rel)? {
            checkout_paths.push(rel.clone());
        } else {
            remove_paths.push(rel.clone());
        }
    }

    if !checkout_paths.is_empty() {
        let mut args: Vec<&str> = Vec::with_capacity(checkout_paths.len() + 3);
        args.push("checkout");
        args.push(&tree);
        args.push("--");
        for rel in &checkout_paths {
            args.push(rel.as_str());
        }
        run_ok(&wt_canon, &args)?;
    }

    if !remove_paths.is_empty() {
        let mut args: Vec<&str> = Vec::with_capacity(remove_paths.len() + 4);
        args.push("rm");
        args.push("-f");
        args.push("--ignore-unmatch");
        args.push("--");
        for rel in &remove_paths {
            args.push(rel.as_str());
        }
        run_ok(&wt_canon, &args)?;
        for rel in &remove_paths {
            let target = wt_canon.join(rel);
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if meta.is_file() || meta.file_type().is_symlink() {
                    std::fs::remove_file(&target)
                        .map_err(|e| format!("failed to remove {rel}: {e}"))?;
                }
            }
        }
    }

    let branch_after = resolve_branch(&wt_canon)?;
    let head_after = resolve_head(&wt_canon)?;
    if branch_after != branch_before {
        return Err(format!(
            "HEAD branch attachment changed unexpectedly during restore ({branch_before:?} -> {branch_after:?})"
        ));
    }

    Ok(TurnCheckpointFilesRestore {
        checkpoint_ref: checkpoint_ref.to_string(),
        commit,
        tree,
        branch: branch_after,
        head_before,
        head_after,
        op_snapshot_ref: op_snapshot.op_ref,
        op_snapshot_seq: op_snapshot.seq,
        forced: force,
        restored_paths: clean_paths,
    })
}

/// Resolves whether turn checkpoints are enabled for `cwd` given `settings`:
/// per-repository override keyed by canonical common Git dir first, global
/// default second. When no per-repository overrides are configured, returns
/// `settings.enabled` immediately without spawning Git.
pub fn turn_checkpoint_enabled_for_cwd(
    cwd: &Path,
    settings: &crate::tool_config::TurnCheckpointSettings,
) -> bool {
    if settings.repos.is_empty() {
        return settings.enabled;
    }
    let common_dir = crate::engine::find_git_root(cwd)
        .and_then(|root| resolve_git_common_dir(&root).ok())
        .and_then(|dir| dir.to_str().map(str::to_string));
    settings.effective_for(common_dir.as_deref())
}

/// Captures one turn checkpoint using [`CaptureConfig::production()`] and
/// records the resulting ledger row. Shared by macOS `serve_turn_checkpoint`,
/// off-macOS direct hook capture, and in-process Mavi local sessions so every
/// platform enforces identical secret redaction, `.env` exclusion, untracked
/// caps, and ledger event schema.
pub(crate) fn capture_and_record_turn_checkpoint(
    root: &str,
    request: &CaptureRequest<'_>,
) -> CaptureResult {
    let cfg = CaptureConfig::production();
    let result = capture_turn_checkpoint(root, request, &cfg);
    record_capture_result(root, request.session_id, &result, cfg.now_ms);
    result
}

fn record_capture_result(
    root: &str,
    session_id: Option<&str>,
    result: &CaptureResult,
    now_ms: u64,
) {
    crate::ledger::record_turn_checkpoint_event(
        root,
        session_id,
        result.event.as_str(),
        result.outcome.as_str(),
        result.reason.as_deref(),
        result.ref_name.as_deref(),
        result.head.as_deref(),
        &serde_json::json!({
            "untracked_found": result.omissions.untracked_found,
            "untracked_admitted": result.omissions.untracked_admitted,
            "untracked_omitted": result.omissions.untracked_omitted(),
            "env_files": result.omissions.env_files,
            "secret_flagged": result.omissions.secret_flagged,
            "unreadable_or_special": result.omissions.unreadable_or_special,
            "too_large": result.omissions.too_large,
            "nested_repos": result.omissions.nested_repos,
            "tool_state": result.omissions.tool_state,
            "wholesale": result.omissions.wholesale,
            "wholesale_detail": result.omissions.wholesale_detail,
            "cap_files": result.omissions.cap_files,
            "cap_bytes": result.omissions.cap_bytes,
            "found_bytes": result.omissions.found_bytes,
            "pruned": result.pruned,
            "prune_error": result.prune_error,
        }),
        now_ms,
    );
}

/// Triggers an asynchronous, coalesced catch-up when a `TurnEnd` hook arrives
/// for a trusted repository. Untrusted repositories and `TurnStart` events
/// never trigger catch-up.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn maybe_trigger_turn_end_catch_up(event: TurnEvent, root: &str) -> bool {
    maybe_trigger_turn_end_catch_up_with(event, root, crate::ingest::trigger_catch_up_coalesced)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn maybe_trigger_turn_end_catch_up_with(
    event: TurnEvent,
    root: &str,
    trigger: impl FnOnce(&str) -> bool,
) -> bool {
    if event != TurnEvent::TurnEnd {
        return false;
    }
    if crate::repository_trust::require(Path::new(root)).is_err() {
        return false;
    }
    trigger(root)
}

// ── the app-side handler ──────────────────────────────────────────────────────

/// Handles [`crate::desktop::instance::Request::RecordTurnCheckpoint`] inside
/// the primary desktop process. The app owns the decision, not the hook: with
/// turn checkpoints off for this repository (per-repo override first, global
/// default second), the answer is `skipped`, and no worktree hashing runs, no
/// ref is written and no ledger row is appended. Otherwise every attempt writes
/// one ledger row naming its outcome; the reply carries the same result.
#[cfg(target_os = "macos")]
pub fn serve_turn_checkpoint(
    request: &crate::desktop::instance::Request,
) -> Result<serde_json::Value, String> {
    let settings = crate::tool_config::turn_checkpoint_settings();
    serve_turn_checkpoint_with(request, &|cwd| {
        turn_checkpoint_enabled_for_cwd(cwd, &settings)
    })
}

/// [`serve_turn_checkpoint`] with where the setting is read from passed in.
#[cfg(target_os = "macos")]
pub(crate) fn serve_turn_checkpoint_with(
    request: &crate::desktop::instance::Request,
    enabled: &dyn Fn(&Path) -> bool,
) -> Result<serde_json::Value, String> {
    let crate::desktop::instance::Request::RecordTurnCheckpoint {
        cwd,
        session_id,
        event,
        label,
        ..
    } = request
    else {
        return Err("not a turn-checkpoint request".into());
    };
    let event = TurnEvent::parse(event).ok_or("unknown turn checkpoint event")?;
    if !enabled(Path::new(cwd)) {
        return serde_json::to_value(CaptureResult::bare(
            CaptureOutcome::Skipped,
            event,
            Some("turn checkpoints are off for this repository".into()),
        ))
        .map_err(|e| e.to_string());
    }
    let root = find_git_root(Path::new(cwd))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.clone());
    let result = capture_and_record_turn_checkpoint(
        &root,
        &CaptureRequest {
            event,
            session_id: session_id.as_deref(),
            label: label.as_deref(),
        },
    );
    // Schedule an asynchronous, coalesced catch-up after TurnEnd so newly
    // finished agent transcripts are ingested and announced via `ledger-appended`
    // without blocking the hook reply.
    let _ = maybe_trigger_turn_end_catch_up(event, &root);
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "turn_checkpoint_tests.rs"]
mod tests;
