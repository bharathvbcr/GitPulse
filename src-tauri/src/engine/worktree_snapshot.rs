//! Unified `v2` multi-tree worktree snapshot capture, apply, and pre-flight
//! preview engine shared by turn checkpoints (`refs/gitpulse/turns/*`) and
//! agent operation snapshots (`refs/gitpulse/ops/*`).
//!
//! A `v2` snapshot captures three distinct Git trees using private 0600
//! temporary index files (never touching `.git/index`, `.git/config`,
//! `refs/stash`, `refs/gitpulse/*`, or `refs/remotes/*`):
//!
//! 1. `index_tree`: exact staged index contents before `add -u`.
//! 2. `worktree_tree`: tracked working-tree contents after `add -u`.
//! 3. `untracked_tree`: admitted untracked files (filtered by `.env*`,
//!    `dc_redact` secret scan, file/total size caps, and scan time budget).
//!
//! All three trees are pinned for Git GC via a `manifest_tree` built with
//! `git mktree` (`index`, `untracked`, `worktree` subtrees). Applying a `v2`
//! snapshot reconciles tracked worktree, staged index, and untracked files
//! separately while leaving omitted files (such as `.env*` or oversized files)
//! untouched on disk. Legacy `v1` checkpoints and op snapshots remain readable
//! and restorable through explicit compatibility paths.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, git_with_index, resolve_git_common_dir,
    validate_repo,
};
use crate::engine::git_writer::{validate_oid, AskerDeadline, GitWriter, OP_REF_PREFIX};
use crate::engine::process::BoundedRun;
use crate::engine::turn_checkpoint::{
    CaptureConfig, Omissions, MAX_SCAN_FILE_BYTES, TURN_REF_PREFIX,
};
use crate::ipc_error::CommandError;

/// Current multi-tree snapshot format version.
pub const WORKTREE_SNAPSHOT_VERSION: u32 = 2;

/// Maximum number of omitted file names surfaced in metadata/preview notices.
pub const MAX_OMITTED_SAMPLES: usize = 8;

/// Git options every private-index command runs with so no shared index or
/// fsmonitor daemon state is written on the snapshot's behalf.
pub(crate) const STAGING_FLAGS: [&str; 4] =
    ["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"];

/// Result of capturing a `v2` multi-tree worktree snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedWorktreeSnapshot {
    /// Staged index tree (captured before `add -u`).
    pub index_tree: String,
    /// Tracked working tree (captured after `add -u`).
    pub worktree_tree: String,
    /// Admitted untracked files tree (or empty tree OID when none admitted).
    pub untracked_tree: String,
    /// Combined `worktree_tree + untracked_tree` (used as the commit tree for
    /// turn checkpoints so `git diff` / `--numstat` include untracked files).
    pub combined_tree: String,
    /// Wrapper tree (`index`, `untracked`, `worktree`) that keeps all three
    /// trees GC-reachable from a single commit or parent.
    pub manifest_tree: String,
    /// Structured manifest of omitted untracked files.
    pub omissions: Omissions,
    /// Bounded sample of omitted untracked file names for pre-flight warnings.
    pub omitted_samples: Vec<String>,
}

/// Failure modes for [`capture_worktree_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeCaptureError {
    /// The worktree is in a state that cannot be snapshotted (e.g. unmerged index).
    Skipped(String),
    /// A Git command or filesystem check failed.
    Failed(String),
    /// The caller's op-snapshot deadline elapsed before capture completed.
    DeadlinePassed,
}

/// Target trees for [`apply_worktree_snapshot`], supporting both `v2`
/// multi-tree snapshots and legacy `v1` compatibility paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeSnapshotTrees {
    V2 {
        index_tree: String,
        worktree_tree: String,
        untracked_tree: String,
        omissions: Omissions,
    },
    V1Checkpoint {
        combined_tree: String,
        omissions: Omissions,
    },
    V1OpSnapshot {
        stash_oid: Option<String>,
        head_changed: bool,
        confirm_dirty: bool,
    },
}

/// Summary of worktree mutations performed by [`apply_worktree_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplySnapshotOutcome {
    pub worktree_restored: bool,
    pub untracked_removed: usize,
    pub untracked_restored: usize,
    pub omissions: Omissions,
}

/// One reference move or deletion surfaced by [`preview_worktree_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRefChange {
    pub refname: String,
    pub from_oid: Option<String>,
    pub to_oid: Option<String>,
    /// One of `"unchanged"`, `"moved"`, `"restore_deleted"`, or `"will_delete"`.
    pub status: String,
}

/// Pre-flight impact preview shared by `ReflogViewer.svelte` (op snapshots)
/// and `TurnCheckpointsPanel.svelte` (turn checkpoints).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSnapshotPreview {
    pub target_ref: String,
    /// `"op_snapshot"` or `"turn_checkpoint"`.
    pub kind: String,
    /// `2` for multi-tree `v2` snapshots, `1` for legacy `v1` objects.
    pub version: u32,
    pub seq: Option<u64>,
    pub label: String,
    pub head_ref: Option<String>,
    pub head_oid: Option<String>,
    pub refs_to_restore: Vec<SnapshotRefChange>,
    pub refs_to_delete: Vec<SnapshotRefChange>,
    pub staged_files_changed: usize,
    pub worktree_files_changed: usize,
    pub untracked_preserved: usize,
    pub untracked_quarantined: usize,
    pub untracked_restored: usize,
    pub has_dirty_worktree: bool,
    pub omissions: Omissions,
    pub omitted_samples: Vec<String>,
}

// ── private temporary index ───────────────────────────────────────────────────

/// A private 0600 index file, removed (with its lock sibling) on every exit
/// path via `Drop`.
pub(crate) struct TempIndex {
    pub(crate) path: PathBuf,
}

impl TempIndex {
    pub(crate) fn create(dir: Option<&Path>) -> Result<Self, String> {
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
    pub(crate) fn seed_from(&self, source: &Path) -> Result<bool, String> {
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
    std::env::temp_dir().join("gitpulse-turn-checkpoint-tests")
}

#[cfg(not(test))]
fn default_index_dir() -> PathBuf {
    let base = crate::tool_config::default_cache_dir().unwrap_or_else(std::env::temp_dir);
    let dir = base.join("turn-checkpoints");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    dir
}

// ── low-level Git helpers ─────────────────────────────────────────────────────

fn run(repo: &Path, args: &[&str]) -> Result<BoundedRun, String> {
    git_captured(repo, args)
        .and_then(|r| r.require_complete("git"))
        .map_err(|e| e.message().to_string())
}

fn stderr_text(r: &BoundedRun) -> String {
    String::from_utf8_lossy(&r.stderr[..r.stderr.len().min(500)])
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

pub(crate) fn empty_tree_oid(repo: &Path) -> Result<String, String> {
    let finished = git_captured_with_stdin(repo, &["mktree"], b"")
        .and_then(|r| r.require_complete("git"))
        .map_err(|e| e.message().to_string())?;
    if !finished.success {
        return Err(format!("git mktree failed: {}", stderr_text(&finished)));
    }
    let oid = String::from_utf8_lossy(&finished.stdout).trim().to_string();
    validate_oid(&oid).map_err(|e| e.message().to_string())?;
    Ok(oid)
}

pub(crate) fn build_manifest_tree(
    repo: &Path,
    index_tree: &str,
    worktree_tree: &str,
    untracked_tree: &str,
) -> Result<String, String> {
    validate_oid(index_tree).map_err(|e| e.message().to_string())?;
    validate_oid(worktree_tree).map_err(|e| e.message().to_string())?;
    validate_oid(untracked_tree).map_err(|e| e.message().to_string())?;
    let input = format!(
        "040000 tree {index_tree}\tindex\n040000 tree {untracked_tree}\tuntracked\n040000 tree {worktree_tree}\tworktree\n"
    );
    let finished = git_captured_with_stdin(repo, &["mktree"], input.as_bytes())
        .and_then(|r| r.require_complete("git"))
        .map_err(|e| e.message().to_string())?;
    if !finished.success {
        return Err(format!(
            "git mktree (manifest) failed: {}",
            stderr_text(&finished)
        ));
    }
    let oid = String::from_utf8_lossy(&finished.stdout).trim().to_string();
    validate_oid(&oid).map_err(|e| e.message().to_string())?;
    Ok(oid)
}

pub(crate) fn list_tree_paths(repo: &Path, tree_oid: &str) -> Result<Vec<Vec<u8>>, String> {
    validate_oid(tree_oid).map_err(|e| e.message().to_string())?;
    let finished = run(repo, &["ls-tree", "-r", "-z", "--name-only", tree_oid])?;
    if !finished.success {
        return Err(format!("git ls-tree failed: {}", stderr_text(&finished)));
    }
    Ok(finished
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

fn diff_tree_file_count(repo: &Path, tree_a: &str, tree_b: &str) -> Result<usize, String> {
    if tree_a == tree_b {
        return Ok(0);
    }
    let finished = run(
        repo,
        &[
            "diff-tree",
            "--no-renames",
            "--name-only",
            "-r",
            "-z",
            tree_a,
            tree_b,
        ],
    )?;
    if !finished.success {
        return Err(format!("git diff-tree failed: {}", stderr_text(&finished)));
    }
    Ok(finished
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .count())
}

fn verify_tree_exists(repo: &Path, oid: &str) -> Result<(), String> {
    validate_oid(oid).map_err(|e| e.message().to_string())?;
    let check = run(repo, &["cat-file", "-e", &format!("{oid}^{{tree}}")])?;
    if !check.success {
        return Err(format!("snapshot tree {oid} is missing or invalid"));
    }
    Ok(())
}

// ── untracked admission & staging ─────────────────────────────────────────────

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

fn sample_name(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    raw.chars()
        .filter(|c| !c.is_control() && *c != ',')
        .take(120)
        .collect()
}

fn push_sample(samples: &mut Vec<String>, bytes: &[u8]) {
    if samples.len() >= MAX_OMITTED_SAMPLES {
        return;
    }
    let name = sample_name(bytes);
    if !name.is_empty() && !samples.contains(&name) {
        samples.push(name);
    }
}

enum Candidate {
    File(PathBuf),
    Symlink(PathBuf),
}

fn is_env_name(name: &[u8]) -> bool {
    name.starts_with(b".env")
}

fn is_tool_state_path(path: &[u8]) -> bool {
    path == b".devcouncil"
        || path.starts_with(b".devcouncil/")
        || path == b".devmap"
        || path.starts_with(b".devmap/")
}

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

struct UntrackedAdmission {
    admitted: Vec<Vec<u8>>,
    omissions: Omissions,
    omitted_samples: Vec<String>,
}

fn wholesale(
    mut omissions: Omissions,
    omitted_samples: Vec<String>,
    code: &str,
    detail: String,
) -> UntrackedAdmission {
    omissions.untracked_admitted = 0;
    omissions.wholesale = Some(code.to_string());
    omissions.wholesale_detail = Some(detail);
    UntrackedAdmission {
        admitted: Vec::new(),
        omissions,
        omitted_samples,
    }
}

/// Decides which untracked files may enter the snapshot. Every path that is
/// not admitted is counted under the reason it was left out.
fn admit_untracked(
    repo: &Path,
    index: &Path,
    cfg: &CaptureConfig,
    deadline: Option<AskerDeadline>,
) -> Result<UntrackedAdmission, WorktreeCaptureError> {
    let mut om = Omissions {
        cap_files: cfg.max_untracked_files,
        cap_bytes: cfg.max_untracked_bytes,
        ..Omissions::default()
    };
    let mut samples = Vec::new();
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.extend(["ls-files", "--others", "--exclude-standard", "-z"]);
    let listing = match git_with_index(repo, index, &args, b"") {
        Ok(bytes) => bytes,
        Err(e) => {
            return Ok(wholesale(
                om,
                samples,
                "listing_failed",
                e.message().to_string(),
            ))
        }
    };
    let entries: Vec<&[u8]> = listing
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    om.untracked_found = entries.len();
    if entries.is_empty() {
        return Ok(UntrackedAdmission {
            admitted: Vec::new(),
            omissions: om,
            omitted_samples: samples,
        });
    }
    if entries.len() > cfg.max_untracked_files {
        for entry in entries.iter().take(MAX_OMITTED_SAMPLES) {
            push_sample(&mut samples, entry);
        }
        let detail = format!(
            "{} untracked files exceed the cap of {}",
            entries.len(),
            cfg.max_untracked_files
        );
        return Ok(wholesale(om, samples, "cap_exceeded", detail));
    }

    let mut candidates: Vec<(Vec<u8>, Candidate)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in entries {
        if deadline.is_some_and(|d| d.has_passed()) {
            return Err(WorktreeCaptureError::DeadlinePassed);
        }
        if entry.ends_with(b"/") {
            om.nested_repos += 1;
            push_sample(&mut samples, entry);
            continue;
        }
        if is_tool_state_path(entry) {
            om.tool_state += 1;
            continue;
        }
        let name = entry.rsplit(|b| *b == b'/').next().unwrap_or(entry);
        if is_env_name(name) {
            om.env_files += 1;
            push_sample(&mut samples, entry);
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
                push_sample(&mut samples, entry);
                let detail = format!(
                    "{} untracked files hold at least {total_bytes} bytes; the cap is {}",
                    om.untracked_found, cfg.max_untracked_bytes
                );
                return Ok(wholesale(om, samples, "cap_exceeded", detail));
            }
            candidates.push((entry.to_vec(), Candidate::File(full)));
        } else {
            om.unreadable_or_special += 1;
            push_sample(&mut samples, entry);
        }
    }
    om.found_bytes = total_bytes;

    let started = Instant::now();
    let mut admitted = Vec::new();
    for (entry, candidate) in candidates {
        if deadline.is_some_and(|d| d.has_passed()) {
            return Err(WorktreeCaptureError::DeadlinePassed);
        }
        if started.elapsed() > cfg.scan_budget {
            let detail = format!("the scan passed its {:?} bound", cfg.scan_budget);
            return Ok(wholesale(om, samples, "scan_timeout", detail));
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
                push_sample(&mut samples, &entry);
                continue;
            }
            Err(_) => {
                om.unreadable_or_special += 1;
                push_sample(&mut samples, &entry);
                continue;
            }
        };
        match (cfg.scanner)(&bytes) {
            Ok(false) => admitted.push(entry),
            Ok(true) => {
                om.secret_flagged += 1;
                push_sample(&mut samples, &entry);
            }
            Err(e) => return Ok(wholesale(om, samples, "scan_failed", e)),
        }
    }
    om.untracked_admitted = admitted.len();
    Ok(UntrackedAdmission {
        admitted,
        omissions: om,
        omitted_samples: samples,
    })
}

fn stage_paths_into_index(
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
                if paths.is_empty() {
                    return Ok(());
                }
            }
            Err(e) => return Err(e.message().to_string()),
        }
    }
    Err("staging untracked files did not settle".into())
}

fn write_tree_for_index(repo: &Path, index: &Path) -> Result<String, String> {
    let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
    args.push("write-tree");
    let out = git_with_index(repo, index, &args, b"").map_err(|e| e.message().to_string())?;
    let tree = String::from_utf8_lossy(&out).trim().to_string();
    validate_oid(&tree).map_err(|e| e.message().to_string())?;
    Ok(tree)
}

// ── capture ───────────────────────────────────────────────────────────────────

/// Captures a `v2` multi-tree worktree snapshot (staged `index_tree`, tracked
/// `worktree_tree`, admitted `untracked_tree`, optional `combined_tree`, and
/// GC-pinning `manifest_tree`) without modifying the real index, `HEAD`,
/// `refs/stash`, `.git/config`, or any working tree file.
pub fn capture_worktree_snapshot(
    repo: &Path,
    cfg: &CaptureConfig,
    has_head: bool,
    build_combined_tree: bool,
) -> Result<CapturedWorktreeSnapshot, WorktreeCaptureError> {
    capture_worktree_snapshot_with_deadline(repo, cfg, has_head, build_combined_tree, None)
}

/// [`capture_worktree_snapshot`] with an optional op-snapshot deadline budget.
pub(crate) fn capture_worktree_snapshot_with_deadline(
    repo: &Path,
    cfg: &CaptureConfig,
    has_head: bool,
    build_combined_tree: bool,
    deadline: Option<AskerDeadline>,
) -> Result<CapturedWorktreeSnapshot, WorktreeCaptureError> {
    if deadline.is_some_and(|d| d.has_passed()) {
        return Err(WorktreeCaptureError::DeadlinePassed);
    }

    let temp = TempIndex::create(cfg.index_dir.as_deref()).map_err(WorktreeCaptureError::Failed)?;
    let real_index = run_ok(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )
    .map_err(WorktreeCaptureError::Failed)?;

    if !matches!(temp.seed_from(Path::new(&real_index)), Ok(true)) {
        let _ = std::fs::remove_file(&temp.path);
        if has_head {
            let mut args: Vec<&str> = STAGING_FLAGS.to_vec();
            args.extend(["read-tree", "HEAD"]);
            git_with_index(repo, &temp.path, &args, b"")
                .map_err(|e| WorktreeCaptureError::Failed(e.message().to_string()))?;
        }
    }

    let mut unmerged_args: Vec<&str> = STAGING_FLAGS.to_vec();
    unmerged_args.extend(["ls-files", "--unmerged", "-z"]);
    let unmerged = git_with_index(repo, &temp.path, &unmerged_args, b"")
        .map_err(|e| WorktreeCaptureError::Failed(e.message().to_string()))?;
    if !unmerged.is_empty() {
        return Err(WorktreeCaptureError::Skipped(
            "the index holds unmerged entries: a merge or rebase is parked".into(),
        ));
    }

    // 1. Exact staged index tree before `add -u`.
    let index_tree =
        write_tree_for_index(repo, &temp.path).map_err(WorktreeCaptureError::Failed)?;

    if deadline.is_some_and(|d| d.has_passed()) {
        return Err(WorktreeCaptureError::DeadlinePassed);
    }

    // 2. Tracked working tree after `add -u`.
    let mut add_args: Vec<&str> = STAGING_FLAGS.to_vec();
    add_args.extend(["add", "-u"]);
    git_with_index(repo, &temp.path, &add_args, b"")
        .map_err(|e| WorktreeCaptureError::Failed(e.message().to_string()))?;

    #[cfg(test)]
    if cfg.inject_failure == Some("after_tracked") {
        return Err(WorktreeCaptureError::Failed(
            "injected failure after staging tracked changes".into(),
        ));
    }

    let worktree_tree =
        write_tree_for_index(repo, &temp.path).map_err(WorktreeCaptureError::Failed)?;

    // 3. Admitted untracked tree (using a dedicated empty private index).
    let mut untracked = admit_untracked(repo, &temp.path, cfg, deadline)?;

    let untracked_tree = if untracked.admitted.is_empty() {
        empty_tree_oid(repo).map_err(WorktreeCaptureError::Failed)?
    } else {
        let untracked_index =
            TempIndex::create(cfg.index_dir.as_deref()).map_err(WorktreeCaptureError::Failed)?;
        let _ = std::fs::remove_file(&untracked_index.path);
        stage_paths_into_index(
            repo,
            &untracked_index.path,
            &mut untracked.admitted,
            &mut untracked.omissions,
        )
        .map_err(WorktreeCaptureError::Failed)?;
        let tree = write_tree_for_index(repo, &untracked_index.path)
            .map_err(WorktreeCaptureError::Failed)?;
        drop(untracked_index);
        tree
    };

    let combined_tree = if !build_combined_tree || untracked.admitted.is_empty() {
        worktree_tree.clone()
    } else {
        stage_paths_into_index(
            repo,
            &temp.path,
            &mut untracked.admitted,
            &mut untracked.omissions,
        )
        .map_err(WorktreeCaptureError::Failed)?;
        write_tree_for_index(repo, &temp.path).map_err(WorktreeCaptureError::Failed)?
    };

    drop(temp);

    if deadline.is_some_and(|d| d.has_passed()) {
        return Err(WorktreeCaptureError::DeadlinePassed);
    }

    let manifest_tree = build_manifest_tree(repo, &index_tree, &worktree_tree, &untracked_tree)
        .map_err(WorktreeCaptureError::Failed)?;

    Ok(CapturedWorktreeSnapshot {
        index_tree,
        worktree_tree,
        untracked_tree,
        combined_tree,
        manifest_tree,
        omissions: untracked.omissions,
        omitted_samples: untracked.omitted_samples,
    })
}

// ── apply ─────────────────────────────────────────────────────────────────────

fn is_safe_relative_worktree_path(rel: &Path) -> bool {
    let mut comps = rel.components().peekable();
    if comps.peek().is_none() {
        return false;
    }
    for comp in comps {
        match comp {
            Component::Normal(seg) => {
                if seg == ".git" {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn remove_backed_up_untracked(worktree: &Path, safety_paths: &[Vec<u8>]) -> Result<usize, String> {
    let mut removed = 0usize;
    for raw in safety_paths {
        if is_tool_state_path(raw) {
            continue;
        }
        let name = raw.rsplit(|b| *b == b'/').next().unwrap_or(raw.as_slice());
        if is_env_name(name) {
            continue;
        }
        let Some(rel) = path_from_bytes(raw) else {
            continue;
        };
        if !is_safe_relative_worktree_path(&rel) {
            continue;
        }
        let full = worktree.join(&rel);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if meta.file_type().is_dir() {
            continue;
        }
        std::fs::remove_file(&full).map_err(|e| {
            format!(
                "failed to remove backed-up untracked file {}: {e}",
                rel.display()
            )
        })?;
        removed += 1;
        // Prune any empty directories left behind without ever leaving `worktree`.
        let mut cursor = full.parent();
        while let Some(dir) = cursor {
            if dir == worktree || !dir.starts_with(worktree) {
                break;
            }
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
            cursor = dir.parent();
        }
    }
    Ok(removed)
}

fn materialize_untracked_tree(worktree: &Path, untracked_tree: &str) -> Result<usize, String> {
    let paths = list_tree_paths(worktree, untracked_tree)?;
    if paths.is_empty() {
        return Ok(0);
    }
    let temp = TempIndex::create(None)?;
    let _ = std::fs::remove_file(&temp.path);
    let mut read_args: Vec<&str> = STAGING_FLAGS.to_vec();
    read_args.extend(["read-tree", untracked_tree]);
    git_with_index(worktree, &temp.path, &read_args, b"").map_err(|e| e.message().to_string())?;
    let mut checkout_args: Vec<&str> = STAGING_FLAGS.to_vec();
    checkout_args.extend(["checkout-index", "-a", "-f"]);
    git_with_index(worktree, &temp.path, &checkout_args, b"")
        .map_err(|e| e.message().to_string())?;
    drop(temp);
    Ok(paths.len())
}

fn format_apply_error(
    detail: impl std::fmt::Display,
    safety_snapshot_ref: Option<&str>,
) -> CommandError {
    match safety_snapshot_ref {
        Some(safety_ref) => format!(
            "Failed to apply worktree snapshot ({detail}); pre-op state remains preserved at {safety_ref}."
        )
        .into(),
        None => format!("Failed to apply worktree snapshot ({detail}).").into(),
    }
}

/// Applies a `v2` or legacy `v1` worktree snapshot to `worktree`.
///
/// For `v2` snapshots, reconciles tracked worktree files (`worktree_tree`),
/// staged index entries (`index_tree`), and admitted untracked files
/// (`untracked_tree`) separately without touching omitted files on disk.
/// Any failure fails closed and reports `safety_snapshot_ref` when provided.
pub fn apply_worktree_snapshot(
    worktree: &Path,
    target: &WorktreeSnapshotTrees,
    safety_untracked_tree: Option<&str>,
    safety_snapshot_ref: Option<&str>,
) -> Result<ApplySnapshotOutcome, CommandError> {
    match target {
        WorktreeSnapshotTrees::V2 {
            index_tree,
            worktree_tree,
            untracked_tree,
            omissions,
        } => {
            verify_tree_exists(worktree, index_tree)
                .and_then(|()| verify_tree_exists(worktree, worktree_tree))
                .and_then(|()| verify_tree_exists(worktree, untracked_tree))
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;

            let safety_paths = match safety_untracked_tree {
                Some(tree) => list_tree_paths(worktree, tree)
                    .map_err(|e| format_apply_error(e, safety_snapshot_ref))?,
                None => Vec::new(),
            };

            // 1. Remove backed-up untracked files (omitted files such as `.env*`
            //    were never in `safety_paths`, so they remain untouched on disk).
            let untracked_removed = remove_backed_up_untracked(worktree, &safety_paths)
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;

            // 2. Reconcile tracked worktree files.
            run_ok(worktree, &["read-tree", "--reset", "-u", worktree_tree])
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;

            // 3. Reconcile staged index without modifying working tree files.
            run_ok(worktree, &["read-tree", "--reset", index_tree])
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;

            // Refresh stat cache for unchanged entries (exit code 1 is expected
            // when working tree has unstaged diffs, so ignore non-zero status).
            let _ = git_captured(worktree, &["update-index", "-q", "--refresh"]);

            // 4. Materialize target untracked files using a private index.
            let untracked_restored = materialize_untracked_tree(worktree, untracked_tree)
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;

            Ok(ApplySnapshotOutcome {
                worktree_restored: true,
                untracked_removed,
                untracked_restored,
                omissions: omissions.clone(),
            })
        }
        WorktreeSnapshotTrees::V1Checkpoint {
            combined_tree,
            omissions,
        } => {
            verify_tree_exists(worktree, combined_tree)
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;
            run_ok(worktree, &["read-tree", "--reset", "-u", combined_tree])
                .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;
            // Legacy v1 checkpoints merged everything into one tree; reset the
            // index back to HEAD (without `-u`) so tracked edits remain unstaged
            // rather than flattened into the staging area.
            let head_exists = git_captured(worktree, &["rev-parse", "--verify", "-q", "HEAD"])
                .map(|r| r.success)
                .unwrap_or(false);
            if head_exists {
                run_ok(worktree, &["read-tree", "--reset", "HEAD"])
                    .map_err(|e| format_apply_error(e, safety_snapshot_ref))?;
                let _ = git_captured(worktree, &["update-index", "-q", "--refresh"]);
            }
            Ok(ApplySnapshotOutcome {
                worktree_restored: true,
                untracked_removed: 0,
                untracked_restored: 0,
                omissions: omissions.clone(),
            })
        }
        WorktreeSnapshotTrees::V1OpSnapshot {
            stash_oid,
            head_changed,
            confirm_dirty,
        } => {
            let head_exists = git_captured(worktree, &["rev-parse", "--verify", "-q", "HEAD"])
                .map(|r| r.success)
                .unwrap_or(false);
            let mut worktree_restored = false;
            if (*head_changed || (*confirm_dirty && stash_oid.is_some())) && head_exists {
                git_text(worktree, &["read-tree", "--reset", "-u", "HEAD"])
                    .map_err(|e| format_apply_error(e.message(), safety_snapshot_ref))?;
                worktree_restored = true;
            }
            if let Some(stash_oid) = stash_oid {
                let apply = git_captured(worktree, &["stash", "apply", "--index", stash_oid])?;
                if !apply.success {
                    if head_exists {
                        let _ = git_text(worktree, &["read-tree", "--reset", "-u", "HEAD"]);
                    }
                    let stderr = String::from_utf8_lossy(&apply.stderr).trim().to_string();
                    let stdout = String::from_utf8_lossy(&apply.stdout).trim().to_string();
                    let detail = if stderr.is_empty() { stdout } else { stderr };
                    let safety_note = safety_snapshot_ref
                        .map(|r| format!("; pre-op safety snapshot preserved at {r}"))
                        .unwrap_or_default();
                    return Err(format!(
                        "Restored refs, but applying legacy pre-op stash {stash_oid} failed ({detail}){safety_note}."
                    )
                    .into());
                }
                worktree_restored = true;
            }
            Ok(ApplySnapshotOutcome {
                worktree_restored,
                untracked_removed: 0,
                untracked_restored: 0,
                omissions: Omissions::default(),
            })
        }
    }
}

// ── pre-flight preview ────────────────────────────────────────────────────────

fn compute_worktree_impact(
    worktree: &Path,
    target_index_tree: Option<&str>,
    target_worktree_tree: Option<&str>,
    target_untracked_tree: Option<&str>,
    target_omissions: &Omissions,
    target_omitted_samples: &[String],
) -> Result<
    (
        usize,
        usize,
        usize,
        usize,
        usize,
        bool,
        Omissions,
        Vec<String>,
    ),
    CommandError,
> {
    let has_dirty_worktree = working_tree_has_user_changes(worktree)?;
    let has_head = git_captured(worktree, &["rev-parse", "--verify", "-q", "HEAD"])
        .map(|r| r.success)
        .unwrap_or(false);
    let current =
        match capture_worktree_snapshot(worktree, &CaptureConfig::production(), has_head, false) {
            Ok(snap) => Some(snap),
            Err(WorktreeCaptureError::Skipped(_)) => None,
            Err(WorktreeCaptureError::Failed(msg)) => return Err(msg.into()),
            Err(WorktreeCaptureError::DeadlinePassed) => None,
        };

    let mut staged_changed = 0usize;
    let mut worktree_changed = 0usize;
    let mut untracked_preserved = 0usize;
    let mut untracked_quarantined = 0usize;
    let mut untracked_restored = 0usize;

    if let Some(cur) = &current {
        if let Some(tgt_idx) = target_index_tree {
            staged_changed = diff_tree_file_count(worktree, &cur.index_tree, tgt_idx)
                .map_err(CommandError::from)?;
        }
        if let Some(tgt_wt) = target_worktree_tree {
            worktree_changed = diff_tree_file_count(worktree, &cur.worktree_tree, tgt_wt)
                .map_err(CommandError::from)?;
        }
        let cur_untracked: HashSet<Vec<u8>> = list_tree_paths(worktree, &cur.untracked_tree)
            .map_err(CommandError::from)?
            .into_iter()
            .collect();
        untracked_preserved = cur_untracked.len();
        if let Some(tgt_untracked_oid) = target_untracked_tree {
            let tgt_untracked: HashSet<Vec<u8>> = list_tree_paths(worktree, tgt_untracked_oid)
                .map_err(CommandError::from)?
                .into_iter()
                .collect();
            untracked_quarantined = cur_untracked.difference(&tgt_untracked).count();
            untracked_restored = tgt_untracked.len();
        }
    }

    let mut omissions = target_omissions.clone();
    let mut omitted_samples = target_omitted_samples.to_vec();
    if !omissions.is_partial() {
        if let Some(cur) = current {
            if cur.omissions.is_partial() {
                omissions = cur.omissions;
                omitted_samples = cur.omitted_samples;
            }
        }
    }

    Ok((
        staged_changed,
        worktree_changed,
        untracked_preserved,
        untracked_quarantined,
        untracked_restored,
        has_dirty_worktree,
        omissions,
        omitted_samples,
    ))
}

fn working_tree_has_user_changes(worktree: &Path) -> Result<bool, CommandError> {
    let raw = git_text(worktree, &["status", "--porcelain=v1", "-z"])?;
    for entry in raw.split('\0') {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let path = &entry[3..];
        if status == "??" && is_tool_state_path(path.as_bytes()) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Computes a unified pre-flight preview for either an agent op snapshot
/// (`refs/gitpulse/ops/<seq>`) or a turn checkpoint (`refs/gitpulse/turns/<key>/<stamp>`).
pub fn preview_worktree_snapshot(
    repo_path: &str,
    worktree_path: Option<&str>,
    target_ref: &str,
) -> Result<WorktreeSnapshotPreview, CommandError> {
    let wt_str = worktree_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(repo_path);
    let repo_canon = validate_repo(repo_path)?;
    let wt_canon = validate_repo(wt_str)?;
    let repo_common = resolve_git_common_dir(&repo_canon)?;
    let wt_common = resolve_git_common_dir(&wt_canon)?;
    if repo_common != wt_common {
        return Err("worktree does not belong to the specified repository".into());
    }

    if let Some(seq_str) = target_ref.strip_prefix(OP_REF_PREFIX) {
        let seq = seq_str
            .parse::<u64>()
            .map_err(|_| format!("Invalid op snapshot ref {target_ref}"))?;
        let inspected = GitWriter::inspect_op_snapshot_for_preview(&repo_canon, seq)?;
        let (
            staged_files_changed,
            worktree_files_changed,
            untracked_preserved,
            untracked_quarantined,
            untracked_restored,
            has_dirty_worktree,
            omissions,
            omitted_samples,
        ) = if wt_canon.join(".git").exists() {
            compute_worktree_impact(
                &wt_canon,
                inspected.index_tree.as_deref(),
                inspected.worktree_tree.as_deref(),
                inspected.untracked_tree.as_deref(),
                &inspected.omissions,
                &inspected.omitted_samples,
            )?
        } else {
            (
                0,
                0,
                0,
                0,
                0,
                false,
                inspected.omissions,
                inspected.omitted_samples,
            )
        };
        return Ok(WorktreeSnapshotPreview {
            target_ref: target_ref.to_string(),
            kind: "op_snapshot".to_string(),
            version: inspected.version,
            seq: Some(seq),
            label: inspected.command,
            head_ref: inspected.head_ref,
            head_oid: inspected.head_oid,
            refs_to_restore: inspected.refs_to_restore,
            refs_to_delete: inspected.refs_to_delete,
            staged_files_changed,
            worktree_files_changed,
            untracked_preserved,
            untracked_quarantined,
            untracked_restored,
            has_dirty_worktree,
            omissions,
            omitted_samples,
        });
    }

    if target_ref.starts_with(TURN_REF_PREFIX) {
        let inspected = crate::engine::turn_checkpoint::inspect_checkpoint_for_preview(
            &repo_canon,
            &wt_canon,
            target_ref,
        )
        .map_err(CommandError::from)?;
        let (
            staged_files_changed,
            worktree_files_changed,
            untracked_preserved,
            untracked_quarantined,
            untracked_restored,
            has_dirty_worktree,
            omissions,
            omitted_samples,
        ) = compute_worktree_impact(
            &wt_canon,
            inspected.index_tree.as_deref(),
            Some(&inspected.worktree_tree),
            inspected.untracked_tree.as_deref(),
            &inspected.omissions,
            &inspected.omitted_samples,
        )?;
        let refs_to_restore = match (&inspected.current_branch, &inspected.current_head) {
            (Some(branch), Some(head)) => vec![SnapshotRefChange {
                refname: branch.clone(),
                from_oid: Some(head.clone()),
                to_oid: Some(head.clone()),
                status: "unchanged".to_string(),
            }],
            _ => Vec::new(),
        };
        return Ok(WorktreeSnapshotPreview {
            target_ref: target_ref.to_string(),
            kind: "turn_checkpoint".to_string(),
            version: inspected.version,
            seq: None,
            label: inspected.label,
            head_ref: inspected.current_branch,
            head_oid: inspected.current_head,
            refs_to_restore,
            refs_to_delete: Vec::new(),
            staged_files_changed,
            worktree_files_changed,
            untracked_preserved,
            untracked_quarantined,
            untracked_restored,
            has_dirty_worktree,
            omissions,
            omitted_samples,
        });
    }

    Err(format!("Preview target ref must begin with {OP_REF_PREFIX} or {TURN_REF_PREFIX}").into())
}
