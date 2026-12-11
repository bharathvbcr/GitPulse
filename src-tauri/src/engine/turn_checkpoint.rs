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
//!   `refs/gitpulse/turns/<key>/<stamp>`, written by the desktop app process
//!   (`serve_turn_checkpoint`), never by the decide-only hook, which only sends
//!   `Request::RecordTurnCheckpoint` over the UID-authenticated single-instance
//!   mailbox and only when `turn_checkpoints.enabled` is set (off by default).
//!   The app does not trust the hook for that: `serve_turn_checkpoint` reads
//!   the setting itself and, when it is off or unreadable, answers `skipped`
//!   before any Git process, ref or ledger row, so a hook of another version
//!   (or any local process that can reach the mailbox) cannot make a worktree
//!   capture while the person has the feature off. Requests are also bounded:
//!   at most [`crate::desktop::instance`]'s `MAX_CHECKPOINT_HANDLERS` (2)
//!   captures are in flight at once, a share of the mailbox's gate slots, and
//!   a further one is answered busy, so a burst of turn boundaries across many
//!   worktrees cannot occupy the mailbox or run unbounded Git work.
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
//! - Concurrency: a per-worktree capture guard, not the repository mutation
//!   lock, so a long capture never blocks a user's commit. A second request for
//!   a worktree whose capture is running is answered `coalesced`.

use std::collections::HashSet;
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
    git_captured, resolve_git_common_dir, validate_repo, validate_repo_git_safe,
};
use crate::engine::git_writer::{
    repo_mutation_lock, validate_oid, validate_ref_name, GitWriter, MAX_OPS,
    MAX_REFERENCE_NAME_LENGTH, OP_EXPIRY_SECS,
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
pub const MAX_LIST_LIMIT: usize = 50;
/// Bytes of patch one diff call returns.
pub const MAX_DIFF_BYTES: usize = 256 * 1024;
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

/// Held for the length of one capture of one worktree.
struct CaptureGuard(PathBuf);

impl CaptureGuard {
    fn try_acquire(worktree: &Path) -> Option<Self> {
        let mut set = running()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set.insert(worktree.to_path_buf())
            .then(|| CaptureGuard(worktree.to_path_buf()))
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        running()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

// ── private temporary index ───────────────────────────────────────────────────

/// A private index file, removed (with its lock sibling) however the capture
/// ends: normal return, early error, or a panic unwinding through it.
#[cfg(test)]
struct TempIndex {
    path: PathBuf,
}

#[cfg(test)]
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

#[cfg(test)]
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

const TURN_STORE_ROOT_NS: &str = "turns";

fn turn_namespace(key: &str) -> String {
    format!("{TURN_STORE_ROOT_NS}/{key}")
}

/// One file delta relative to `head` inside an encrypted turn checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CheckpointFileDelta {
    path: String,
    /// `"100644"`, `"100755"`, or `"120000"`; `None` when deleted.
    mode: Option<String>,
    /// File bytes (or symlink target bytes); `None` when deleted.
    bytes: Option<Vec<u8>>,
    deleted: bool,
}

impl Drop for CheckpointFileDelta {
    fn drop(&mut self) {
        if let Some(ref mut bytes) = self.bytes {
            zeroize::Zeroize::zeroize(bytes);
        }
    }
}

/// Encrypted turn checkpoint payload stored in `SnapshotStore` under `turns/<key>/<stamp>.enc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TurnCheckpointRecord {
    v: u32,
    key: String,
    stamp: String,
    stamp_ms: u64,
    ref_name: String,
    head: String,
    tree: String,
    commit: String,
    event: String,
    label: String,
    session_id: String,
    branch: Option<String>,
    omissions: Omissions,
    files: Vec<CheckpointFileDelta>,
    #[serde(default)]
    scan: crate::engine::snapshot_store::SnapshotScanSummary,
}

#[derive(Debug, Clone)]
struct Tip {
    key: String,
    stamp_ms: u64,
    stamp: String,
    ref_name: String,
    oid: String,
}

fn read_checkpoint_record(
    repo: &Path,
    key: &str,
    stamp: &str,
) -> Result<Option<TurnCheckpointRecord>, String> {
    let store =
        crate::engine::snapshot_store::SnapshotStore::open(repo).map_err(|e| e.to_string())?;
    let Some((_, plaintext)) = store
        .read(&turn_namespace(key), stamp)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let record: TurnCheckpointRecord = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("corrupt turn checkpoint {key}/{stamp}: {e}"))?;
    Ok(Some(record))
}

/// Every well-formed checkpoint record under `prefix`, oldest first.
fn list_tips(repo: &Path, prefix: &str) -> Result<Vec<Tip>, String> {
    let store =
        crate::engine::snapshot_store::SnapshotStore::open(repo).map_err(|e| e.to_string())?;
    let keys: Vec<String> = if prefix == TURN_REF_PREFIX {
        store
            .list_subnamespaces(TURN_STORE_ROOT_NS)
            .map_err(|e| e.to_string())?
    } else if let Some(rest) = prefix.strip_prefix(TURN_REF_PREFIX) {
        let key = rest.trim_end_matches('/');
        if valid_key(key) {
            vec![key.to_string()]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let mut tips = Vec::new();
    for key in keys {
        if !valid_key(&key) {
            continue;
        }
        let stamps = store
            .list(&turn_namespace(&key))
            .map_err(|e| e.to_string())?;
        for stamp in stamps {
            if !valid_stamp(&stamp) {
                continue;
            }
            let Ok(stamp_ms) = stamp.parse::<u64>() else {
                continue;
            };
            let Ok(Some(record)) = read_checkpoint_record(repo, &key, &stamp) else {
                continue;
            };
            tips.push(Tip {
                key: key.clone(),
                stamp_ms,
                stamp,
                ref_name: record.ref_name,
                oid: record.commit,
            });
        }
    }
    tips.sort_by_key(|tip| (tip.key.clone(), tip.stamp_ms));
    Ok(tips)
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

struct AdmittedUntracked {
    path: String,
    mode: String,
    bytes: Vec<u8>,
}

struct Untracked {
    admitted: Vec<AdmittedUntracked>,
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

fn file_mode_for_meta(meta: &std::fs::Metadata) -> &'static str {
    if meta.file_type().is_symlink() {
        return "120000";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return "100755";
        }
    }
    "100644"
}

/// Decides which untracked files may enter the checkpoint. Every path that is
/// not admitted is counted under the reason it was left out.
fn admit_untracked(repo: &Path, cfg: &CaptureConfig) -> Untracked {
    let mut om = Omissions {
        cap_files: cfg.max_untracked_files,
        cap_bytes: cfg.max_untracked_bytes,
        ..Omissions::default()
    };
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["ls-files", "--others", "--exclude-standard", "-z"]);
    let listing = match run(repo, &args) {
        Ok(done) if done.success => done.stdout,
        Ok(done) => return wholesale(om, "listing_failed", stderr_text(&done)),
        Err(e) => return wholesale(om, "listing_failed", e),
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

    let mut candidates: Vec<(Vec<u8>, Candidate, String)> = Vec::new();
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
        let mode = file_mode_for_meta(&meta).to_string();
        let kind = meta.file_type();
        if kind.is_symlink() {
            candidates.push((entry.to_vec(), Candidate::Symlink(full), mode));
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
            candidates.push((entry.to_vec(), Candidate::File(full), mode));
        } else {
            om.unreadable_or_special += 1;
        }
    }
    om.found_bytes = total_bytes;

    let started = Instant::now();
    let mut admitted = Vec::new();
    for (entry, candidate, mode) in candidates {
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
            Ok(false) => {
                if let Ok(path_str) = std::str::from_utf8(&entry) {
                    admitted.push(AdmittedUntracked {
                        path: path_str.to_string(),
                        mode,
                        bytes,
                    });
                } else {
                    om.unreadable_or_special += 1;
                }
            }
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

/// Aggregate byte cap for tracked file deltas in a single turn checkpoint
/// (leaving headroom below `snapshot_store::MAX_RECORD_BYTES` for JSON framing).
const MAX_TRACKED_CAPTURE_BYTES: u64 = 48 * 1024 * 1024;

fn collect_tracked_deltas(repo: &Path) -> Result<Vec<CheckpointFileDelta>, String> {
    let index_exists = run(repo, &["rev-parse", "--git-path", "index"])
        .ok()
        .filter(|out| out.success)
        .map(|out| {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p.exists()
            } else {
                repo.join(p).exists()
            }
        })
        .unwrap_or(true);
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["diff", "--name-status", "--no-renames", "-z", "HEAD", "--"]);
    let diff_out = run(repo, &args)?;
    if !diff_out.success {
        return Err(format!("git diff HEAD failed: {}", stderr_text(&diff_out)));
    }
    let parts: Vec<&[u8]> = diff_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    let mut deltas = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut idx = 0usize;
    while idx + 1 < parts.len() {
        let status = std::str::from_utf8(parts[idx]).unwrap_or("");
        let path_bytes = parts[idx + 1];
        idx += 2;
        let Ok(path) = std::str::from_utf8(path_bytes) else {
            continue;
        };
        let full = repo.join(path);
        if status.starts_with('D') && (index_exists || std::fs::symlink_metadata(&full).is_err()) {
            deltas.push(CheckpointFileDelta {
                path: path.to_string(),
                mode: None,
                bytes: None,
                deleted: true,
            });
            continue;
        }
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&full)
                    .map_err(|e| format!("cannot read symlink {path}: {e}"))?;
                let raw = target.to_string_lossy().into_owned().into_bytes();
                total_bytes = total_bytes.saturating_add(raw.len() as u64);
                if total_bytes > MAX_TRACKED_CAPTURE_BYTES {
                    return Err(format!(
                        "tracked checkpoint changes exceed {MAX_TRACKED_CAPTURE_BYTES} byte limit at {path}"
                    ));
                }
                deltas.push(CheckpointFileDelta {
                    path: path.to_string(),
                    mode: Some("120000".to_string()),
                    bytes: Some(raw),
                    deleted: false,
                });
            }
            Ok(meta) if meta.file_type().is_file() => {
                let remaining = MAX_TRACKED_CAPTURE_BYTES.saturating_sub(total_bytes);
                let Some(bytes) = read_regular_bounded(&full, remaining)
                    .map_err(|e| format!("cannot read tracked file {path}: {e}"))?
                else {
                    return Err(format!(
                        "tracked file {path} exceeds remaining checkpoint size budget ({MAX_TRACKED_CAPTURE_BYTES} bytes)"
                    ));
                };
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                deltas.push(CheckpointFileDelta {
                    path: path.to_string(),
                    mode: Some(file_mode_for_meta(&meta).to_string()),
                    bytes: Some(bytes),
                    deleted: false,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                deltas.push(CheckpointFileDelta {
                    path: path.to_string(),
                    mode: None,
                    bytes: None,
                    deleted: true,
                });
            }
            _ => {}
        }
    }
    Ok(deltas)
}

fn compute_checkpoint_tree_digest(head: &str, files: &[CheckpointFileDelta]) -> String {
    let mut h = Sha256::new();
    h.update(b"wlss-turn-tree-v1\0");
    h.update(head.as_bytes());
    h.update(b"\0");
    for f in files {
        h.update(f.path.as_bytes());
        h.update(b"\0");
        h.update(if f.deleted { b"D" } else { b"F" });
        h.update(f.mode.as_deref().unwrap_or("").as_bytes());
        h.update(b"\0");
        if let Some(bytes) = &f.bytes {
            let bhash = Sha256::digest(bytes);
            h.update(bhash);
        }
        h.update(b"\0");
    }
    let out = h.finalize();
    out.iter()
        .take(20)
        .fold(String::with_capacity(40), |mut acc, b| {
            use std::fmt::Write;
            let _ = write!(acc, "{b:02x}");
            acc
        })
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

    // A parked merge, rebase or cherry-pick leaves unmerged entries.
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["ls-files", "--unmerged", "-z"]);
    let unmerged = run(repo, &args).map_err(Stop::Fail)?;
    if !unmerged.success {
        return fail(format!(
            "git ls-files --unmerged failed: {}",
            stderr_text(&unmerged)
        ));
    }
    if !unmerged.stdout.is_empty() {
        return Err(Stop::Skip(
            "the index holds unmerged entries: a merge or rebase is parked".into(),
        ));
    }

    let tracked_deltas = collect_tracked_deltas(repo).map_err(Stop::Fail)?;

    #[cfg(test)]
    if cfg.inject_failure == Some("after_tracked") {
        return fail("injected failure after staging tracked changes");
    }

    let untracked = admit_untracked(repo, cfg);
    let omissions = untracked.omissions;

    let mut file_map: std::collections::BTreeMap<String, CheckpointFileDelta> =
        std::collections::BTreeMap::new();
    for delta in tracked_deltas {
        file_map.insert(delta.path.clone(), delta);
    }
    for u in untracked.admitted {
        file_map
            .entry(u.path.clone())
            .or_insert(CheckpointFileDelta {
                path: u.path,
                mode: Some(u.mode),
                bytes: Some(u.bytes),
                deleted: false,
            });
    }
    let files: Vec<CheckpointFileDelta> = file_map.into_values().collect();

    // Scan ALL captured files (tracked + staged + untracked) with `leak_scan` (`dc_redact::find_secret`).
    let scan = crate::engine::snapshot_store::scan_named_blobs(
        files
            .iter()
            .filter_map(|f| f.bytes.as_deref().map(|b| (f.path.as_str(), b))),
    );
    if !scan.is_clean() {
        log::warn!(
            "turn checkpoint captured {} potential credential hit(s) in encrypted store (rules: {})",
            scan.hits_total,
            scan.rules.join(", ")
        );
    }

    let store = crate::engine::snapshot_store::SnapshotStore::open(repo)
        .map_err(|e| Stop::Fail(e.to_string()))?;
    crate::engine::snapshot_store::migrate_legacy_snapshot_refs_once(repo)
        .map_err(|e| Stop::Fail(e.into_message()))?;

    let tree = compute_checkpoint_tree_digest(&head, &files);

    let own_prefix = format!("{TURN_REF_PREFIX}{}/", line.key);
    let tips = list_tips(repo, &own_prefix)?;
    if let Some(newest) = tips.last() {
        if let Ok(Some(newest_rec)) = read_checkpoint_record(repo, &newest.key, &newest.stamp) {
            if newest_rec.tree == tree && newest_rec.head == head {
                let mut result =
                    CaptureResult::bare(CaptureOutcome::Unchanged, request.event, None);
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
    }

    let label = request.label.map(sanitize_label).unwrap_or_default();
    let session = sanitize_session(request.session_id);

    // Stamps rise strictly within a key, so ids sort by age even if the clock
    // stepped back, and the create-exclusive write below cannot collide.
    let floor = tips.last().map_or(0, |tip| tip.stamp_ms.saturating_add(1));
    let mut stamp_ms = cfg.now_ms.max(floor);
    let mut created = None;
    let mut last_error = String::new();
    for _ in 0..REF_CREATE_ATTEMPTS {
        let stamp = stamp_text(stamp_ms);
        let ref_name = ref_for(&line.key, &stamp);
        validate_ref_name(&ref_name).map_err(|e| Stop::Fail(e.message().to_string()))?;
        let commit_seed = format!(
            "wlss-turn-commit-v1:{tree}:{head}:{}:{label}:{session}:{stamp}",
            request.event.as_str()
        );
        let commit = crate::engine::snapshot_store::content_digest_40(commit_seed.as_bytes());
        let record = TurnCheckpointRecord {
            v: 1,
            key: line.key.clone(),
            stamp: stamp.clone(),
            stamp_ms,
            ref_name: ref_name.clone(),
            head: head.clone(),
            tree: tree.clone(),
            commit: commit.clone(),
            event: request.event.as_str().to_string(),
            label: label.clone(),
            session_id: session.clone(),
            branch: line.branch.clone(),
            omissions: omissions.clone(),
            files: files.clone(),
            scan: scan.clone(),
        };
        let payload = zeroize::Zeroizing::new(
            serde_json::to_vec(&record)
                .map_err(|e| Stop::Fail(format!("failed to serialize turn checkpoint: {e}")))?,
        );
        match store.create_exclusive(&turn_namespace(&line.key), &stamp, &payload) {
            Ok(_) => {
                created = Some((stamp, ref_name, commit));
                break;
            }
            Err(crate::engine::snapshot_store::StoreError::AlreadyExists(e)) => {
                last_error = e;
                stamp_ms = stamp_ms.saturating_add(1);
            }
            Err(e) => return fail(format!("failed to write encrypted turn checkpoint: {e}")),
        }
    }
    let Some((stamp, ref_name, commit)) = created else {
        return fail(format!(
            "could not create a checkpoint after {REF_CREATE_ATTEMPTS} attempts: {last_error}"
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

/// Deletes checkpoints beyond `cfg.max_keep` for `key` (oldest first) and any
/// checkpoint of any key older than `cfg.expiry_secs`, never `keep_ref`.
/// Unlinks expired ciphertext files immediately from disk.
fn prune(repo: &Path, key: &str, keep_ref: &str, cfg: &CaptureConfig) -> Result<usize, String> {
    let store =
        crate::engine::snapshot_store::SnapshotStore::open(repo).map_err(|e| e.to_string())?;
    let tips = list_tips(repo, TURN_REF_PREFIX)?;
    let now_secs = cfg.now_ms / 1000;
    let mut removed = 0usize;
    let mut survivors: Vec<&Tip> = Vec::new();
    for tip in &tips {
        let expired = tip.ref_name != keep_ref
            && now_secs > tip.stamp_ms / 1000
            && now_secs - tip.stamp_ms / 1000 > cfg.expiry_secs;
        if expired {
            if store
                .delete(&turn_namespace(&tip.key), &tip.stamp)
                .map_err(|e| e.to_string())?
            {
                removed += 1;
            }
        } else if tip.key == key {
            survivors.push(tip);
        }
    }
    let keep = cfg.max_keep.max(1);
    let keep_stamp_ms = survivors
        .iter()
        .find(|tip| tip.ref_name == keep_ref)
        .map(|tip| tip.stamp_ms);
    if survivors.len() > keep {
        let excess = survivors.len() - keep;
        for tip in survivors
            .into_iter()
            .filter(|tip| {
                tip.ref_name != keep_ref && keep_stamp_ms.is_none_or(|k_ms| tip.stamp_ms < k_ms)
            })
            .take(excess)
        {
            if store
                .delete(&turn_namespace(&tip.key), &tip.stamp)
                .map_err(|e| e.to_string())?
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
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
    pub omissions: Omissions,
}

/// A worktree's checkpoints, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointList {
    pub key: String,
    pub entries: Vec<TurnCheckpointSummary>,
    /// All checkpoints this worktree key holds.
    pub total: usize,
    /// True when `entries` is shorter than `total`.
    pub truncated: bool,
}

fn checkpoint_diff_pairs(
    repo: &Path,
    record: &TurnCheckpointRecord,
    against: Option<&TurnCheckpointRecord>,
) -> Vec<crate::engine::snapshot_store::DiffFilePair> {
    let mut paths = std::collections::BTreeSet::new();
    for f in &record.files {
        paths.insert(f.path.clone());
    }
    if let Some(base_rec) = against {
        for f in &base_rec.files {
            paths.insert(f.path.clone());
        }
    }

    let base_commit = against.map_or(record.head.as_str(), |b| b.head.as_str());
    let base_blobs = crate::engine::snapshot_store::read_commit_blob_map(repo, base_commit, &paths);
    let head_blobs = if against.is_some() && base_commit != record.head {
        crate::engine::snapshot_store::read_commit_blob_map(repo, &record.head, &paths)
    } else {
        base_blobs.clone()
    };

    let mut old_map = std::collections::BTreeMap::new();
    let mut new_map = std::collections::BTreeMap::new();

    for path in &paths {
        if let Some((m, b)) = base_blobs.get(path) {
            old_map.insert(path.clone(), (m.clone(), b.clone()));
        }
        if let Some((m, b)) = head_blobs.get(path) {
            new_map.insert(path.clone(), (m.clone(), b.clone()));
        }
    }
    if let Some(base_rec) = against {
        for f in &base_rec.files {
            if f.deleted {
                old_map.remove(&f.path);
            } else if let (Some(m), Some(b)) = (&f.mode, &f.bytes) {
                old_map.insert(f.path.clone(), (m.clone(), b.clone()));
            }
        }
    }
    for f in &record.files {
        if f.deleted {
            new_map.remove(&f.path);
        } else if let (Some(m), Some(b)) = (&f.mode, &f.bytes) {
            new_map.insert(f.path.clone(), (m.clone(), b.clone()));
        }
    }

    crate::engine::snapshot_store::build_diff_pairs(&old_map, &new_map)
}

/// Lists up to `limit` of this worktree's checkpoints, newest first.
pub fn list_turn_checkpoints(repo_path: &str, limit: usize) -> Result<TurnCheckpointList, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    if let Err(e) = crate::engine::snapshot_store::migrate_legacy_snapshot_refs_once(&repo) {
        log::warn!(
            "legacy snapshot migration sweep failed on checkpoint list: {}",
            e.message()
        );
    }
    let line = resolve_line(&repo)?;
    let prefix = format!("{TURN_REF_PREFIX}{}/", line.key);
    let tips = list_tips(&repo, &prefix)?;
    let total = tips.len();
    let limit = limit.clamp(1, MAX_LIST_LIMIT);
    // Newest first; one more than `limit` so the last listed has a baseline.
    let window: Vec<&Tip> = tips.iter().rev().take(limit + 1).collect();
    let mut records: Vec<Option<TurnCheckpointRecord>> = Vec::with_capacity(window.len());
    for tip in &window {
        records.push(read_checkpoint_record(&repo, &tip.key, &tip.stamp)?);
    }
    let mut entries = Vec::new();
    for (position, tip) in window.iter().take(limit).enumerate() {
        let Some(rec) = records[position].as_ref() else {
            continue;
        };
        let prev = records.get(position + 1).and_then(Option::as_ref);
        let pairs = checkpoint_diff_pairs(&repo, rec, prev);
        let (files, additions, deletions) = crate::engine::snapshot_store::compute_numstat(&pairs);
        entries.push(TurnCheckpointSummary {
            id: tip.stamp.clone(),
            ref_name: rec.ref_name.clone(),
            commit: rec.commit.clone(),
            tree: rec.tree.clone(),
            parent: Some(rec.head.clone()),
            created_at: i64::try_from(tip.stamp_ms / 1000).unwrap_or(i64::MAX),
            label: rec.label.clone(),
            event: TurnEvent::parse(&rec.event).map(|e| e.as_str().to_string()),
            session_id: Some(rec.session_id.clone()),
            branch: Some(rec.branch.clone().unwrap_or_else(|| "detached".to_string())),
            files,
            additions,
            deletions,
            stats_complete: true,
            omissions: rec.omissions.clone(),
        });
    }
    Ok(TurnCheckpointList {
        key: line.key,
        truncated: entries.len() < total,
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

fn resolve_checkpoint_record(
    repo: &Path,
    key: &str,
    id: &str,
) -> Result<TurnCheckpointRecord, String> {
    if !valid_stamp(id) {
        return Err("a checkpoint id is the digits of its stamp".into());
    }
    let stamp = stamp_text(id.parse::<u64>().map_err(|_| "the id is not a number")?);
    let ref_name = ref_for(key, &stamp);
    validate_ref_name(&ref_name).map_err(|e| e.message().to_string())?;
    read_checkpoint_record(repo, key, &stamp)?
        .ok_or_else(|| format!("this worktree has no checkpoint {id}"))
}

/// The patch from `against` (or the checkpoint's parent commit) to the
/// checkpoint `id`, rendered in memory from the encrypted snapshot store
/// without calling `git diff` on hidden refs.
pub fn diff_turn_checkpoint(
    repo_path: &str,
    id: &str,
    against: Option<&str>,
) -> Result<TurnCheckpointDiff, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
    let line = resolve_line(&repo)?;
    let record = resolve_checkpoint_record(&repo, &line.key, id)?;
    let against_record = match against {
        Some(other) => Some(resolve_checkpoint_record(&repo, &line.key, other)?),
        None => None,
    };
    let base_commit = against_record
        .as_ref()
        .map_or_else(|| record.head.clone(), |r| r.commit.clone());
    let pairs = checkpoint_diff_pairs(&repo, &record, against_record.as_ref());
    let (patch, truncated) =
        crate::engine::snapshot_store::render_unified_diff(&pairs, MAX_DIFF_BYTES);
    let redacted_patch = dc_redact::redact_secrets(&patch);
    Ok(TurnCheckpointDiff {
        id: id.to_string(),
        against: against.map(str::to_string),
        base_commit,
        commit: record.commit,
        redacted: redacted_patch != patch,
        patch: redacted_patch,
        truncated,
    })
}

// ── restore ───────────────────────────────────────────────────────────────────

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

fn resolve_exact_turn_record(
    repo: &Path,
    checkpoint_ref: &str,
) -> Result<TurnCheckpointRecord, String> {
    let suffix = checkpoint_ref
        .strip_prefix(TURN_REF_PREFIX)
        .ok_or_else(|| format!("checkpoint ref must begin strictly with {TURN_REF_PREFIX}"))?;
    let (key, stamp) = suffix
        .split_once('/')
        .ok_or_else(|| format!("checkpoint ref {checkpoint_ref} does not exist"))?;
    if !valid_key(key) || !valid_stamp(stamp) {
        return Err(format!("checkpoint ref {checkpoint_ref} does not exist"));
    }
    read_checkpoint_record(repo, key, stamp)?
        .ok_or_else(|| format!("checkpoint ref {checkpoint_ref} does not exist"))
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

/// Restores `worktree_path`'s tracked tree and index to `checkpoint_ref` while
/// keeping `HEAD` attached to its branch.
///
/// Refuses non-`refs/gitpulse/turns/` refs, parked multi-step operations,
/// detected credentials unless `confirm_secrets == true`, and dirty worktrees
/// unless `force == true`. Records a pre-restore op snapshot before mutating
/// so the restore is undoable.
pub fn restore_turn_checkpoint(
    repo: &Path,
    worktree_path: &Path,
    checkpoint_ref: &str,
    force: bool,
) -> Result<TurnCheckpointRestore, String> {
    restore_turn_checkpoint_with_options(repo, worktree_path, checkpoint_ref, force, false)
}

/// Restores a turn checkpoint with explicit `confirm_secrets` control for the
/// pre-restore `leak_scan` credential gate.
pub fn restore_turn_checkpoint_with_options(
    repo: &Path,
    worktree_path: &Path,
    checkpoint_ref: &str,
    force: bool,
    confirm_secrets: bool,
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
    // pollute the encrypted op snapshot store.
    let preflight_record = resolve_exact_turn_record(&repo_canon, checkpoint_ref)?;
    let scan = crate::engine::snapshot_store::scan_named_blobs(
        preflight_record
            .files
            .iter()
            .filter_map(|f| f.bytes.as_deref().map(|b| (f.path.as_str(), b))),
    );
    if !scan.is_clean() && !confirm_secrets {
        return Err(crate::engine::snapshot_store::format_secret_block_error(
            &format!("turn checkpoint {checkpoint_ref} restore"),
            &scan,
        ));
    }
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
    let record = resolve_exact_turn_record(&repo_canon, checkpoint_ref)?;
    let live_scan = crate::engine::snapshot_store::scan_named_blobs(
        record
            .files
            .iter()
            .filter_map(|f| f.bytes.as_deref().map(|b| (f.path.as_str(), b))),
    );
    if !live_scan.is_clean() && !confirm_secrets {
        return Err(crate::engine::snapshot_store::format_secret_block_error(
            &format!("turn checkpoint {checkpoint_ref} restore"),
            &live_scan,
        ));
    }
    validate_oid(&record.head).map_err(|e| e.message().to_string())?;

    let branch_before = resolve_branch(&wt_canon)?;
    let head_before = resolve_head(&wt_canon)?;

    // Reset tracked tree & index to the checkpoint's base commit tree without
    // detaching or moving HEAD.
    let base_tree = format!("{}^{{tree}}", record.head);
    run_ok(&wt_canon, &["read-tree", "--reset", "-u", &base_tree])?;

    // Apply encrypted checkpoint file deltas into the worktree.
    for delta in &record.files {
        let is_symlink_delta = delta.mode.as_deref() == Some("120000");
        let dest = crate::engine::snapshot_store::validate_restore_destination(
            &wt_canon,
            &delta.path,
            delta.deleted || is_symlink_delta,
        )?;
        if delta.deleted {
            if dest.exists() || dest.symlink_metadata().is_ok() {
                let _ = std::fs::remove_file(&dest);
            }
            let _ = run(
                &wt_canon,
                &[
                    "--literal-pathspecs",
                    "rm",
                    "--cached",
                    "--ignore-unmatch",
                    "--",
                    &delta.path,
                ],
            );
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating parent dir for {}: {e}", delta.path))?;
        }
        let bytes = delta.bytes.as_deref().unwrap_or(&[]);
        if is_symlink_delta {
            let _ = std::fs::remove_file(&dest);
            #[cfg(unix)]
            {
                let target = std::str::from_utf8(bytes)
                    .map_err(|e| format!("invalid symlink target for {}: {e}", delta.path))?;
                std::os::unix::fs::symlink(target, &dest)
                    .map_err(|e| format!("failed restoring symlink {}: {e}", delta.path))?;
            }
            #[cfg(not(unix))]
            {
                std::fs::write(&dest, bytes)
                    .map_err(|e| format!("failed restoring {}: {e}", delta.path))?;
            }
        } else {
            std::fs::write(&dest, bytes)
                .map_err(|e| format!("failed restoring {}: {e}", delta.path))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if delta.mode.as_deref() == Some("100755") {
                    0o755
                } else {
                    0o644
                };
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode));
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

    Ok(TurnCheckpointRestore {
        checkpoint_ref: checkpoint_ref.to_string(),
        commit: record.commit,
        tree: record.tree,
        branch: branch_after,
        head_before,
        head_after,
        op_snapshot_ref: op_snapshot.op_ref,
        op_snapshot_seq: op_snapshot.seq,
        forced: force,
    })
}

// ── the app-side handler ──────────────────────────────────────────────────────

/// Handles [`crate::desktop::instance::Request::RecordTurnCheckpoint`] inside
/// the primary desktop process. The app owns the decision, not the hook: with
/// `turn_checkpoints.enabled` off or unreadable the answer is `skipped`, and no
/// git process runs, no ref is written and no ledger row is appended (the row
/// needs the repository's address, which reads Git). Otherwise every attempt
/// writes one ledger row naming its outcome; the reply carries the same result.
#[cfg(target_os = "macos")]
pub fn serve_turn_checkpoint(
    request: &crate::desktop::instance::Request,
) -> Result<serde_json::Value, String> {
    serve_turn_checkpoint_with(request, &|| {
        crate::tool_config::turn_checkpoint_settings().enabled
    })
}

/// [`serve_turn_checkpoint`] with where the setting is read from passed in.
#[cfg(target_os = "macos")]
pub(crate) fn serve_turn_checkpoint_with(
    request: &crate::desktop::instance::Request,
    enabled: &dyn Fn() -> bool,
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
    if !enabled() {
        return serde_json::to_value(CaptureResult::bare(
            CaptureOutcome::Skipped,
            event,
            Some("turn checkpoints are off: turn_checkpoints.enabled is not set".into()),
        ))
        .map_err(|e| e.to_string());
    }
    let root = find_git_root(Path::new(cwd))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.clone());
    let cfg = CaptureConfig::production();
    let result = capture_turn_checkpoint(
        &root,
        &CaptureRequest {
            event,
            session_id: session_id.as_deref(),
            label: label.as_deref(),
        },
        &cfg,
    );
    crate::ledger::record_turn_checkpoint_event(
        &root,
        session_id.as_deref(),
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
        cfg.now_ms,
    );
    serde_json::to_value(&result).map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "turn_checkpoint_tests.rs"]
mod tests;
