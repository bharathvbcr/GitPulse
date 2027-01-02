// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded local Git LFS object preview reader and inline `git lfs pull` runner.
//!
//! Reads cached LFS objects directly from `<git-common-dir>/lfs/objects/<aa>/<bb>/<oid>`
//! without adding a parallel native batch client, capping all reads at
//! [`budget::MAX_FILE_BYTES`] and rejecting malformed OIDs before touching the filesystem.

use crate::engine::budget;
use crate::engine::git_cli::{
    git_text, git_text_network, resolve_git_common_dir, set_for_git, validate_repo,
    validate_repo_git_safe,
};
use crate::engine::git_reader::{build_file_blob, FileBlob};
use crate::engine::git_writer::repo_mutation_lock;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Maximum number of tracked files returned by [`read_lfs_status`].
pub const MAX_LFS_FILES: usize = 500;
/// Maximum number of remote file locks returned by [`list_lfs_locks`].
pub const MAX_LFS_LOCKS: usize = 500;

/// Event name emitted while streaming repository tasks (such as `cmd_lfs_pull`) run.
pub const REPO_TASK_PROGRESS_EVENT: &str = "repo-task-progress";

/// Streaming progress payload emitted on [`REPO_TASK_PROGRESS_EVENT`].
///
/// Field-for-field mirror of `RepoTaskProgressEvent` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoTaskProgressEvent {
    pub operation_id: String,
    pub kind: String,
    pub phase: String,
    pub percent: Option<u8>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub files_done: Option<u32>,
    pub files_total: Option<u32>,
    pub message: String,
    pub done: bool,
    pub cancelled: bool,
}

/// Local preview metadata and optional bounded [`FileBlob`] for a single Git LFS object.
///
/// Field-for-field mirror of `LfsObjectPreview` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LfsObjectPreview {
    /// Lowercase 64-character SHA-256 object ID requested by the caller.
    pub oid: String,
    /// Whether the object exists as a regular file in the repository's local LFS cache.
    pub downloaded: bool,
    /// On-disk byte length when present locally; `None` when missing.
    pub size_bytes: Option<u64>,
    /// True when the local object exceeds [`budget::MAX_FILE_BYTES`] and was not read.
    pub oversize: bool,
    /// The byte ceiling enforced for local object previews (`budget::MAX_FILE_BYTES`).
    pub max_bytes: u64,
    /// Optional decoded [`FileBlob`] built with [`build_file_blob`] when `include_blob`
    /// is true and the local object fits within `max_bytes`.
    pub blob: Option<FileBlob>,
}

/// A single Git LFS tracking pattern from `git lfs track`.
///
/// Field-for-field mirror of `LfsTrackRule` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsTrackRule {
    /// Glob pattern tracked by Git LFS (e.g. `*.psd`, `assets/*.bin`).
    pub pattern: String,
    /// Source `.gitattributes` path reported by `git lfs track`.
    pub source: String,
    /// Whether the rule carries the `lockable` attribute.
    pub lockable: bool,
}

/// A single LFS-tracked file entry from `git lfs ls-files -l -s`.
///
/// Field-for-field mirror of `LfsTrackedFile` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsTrackedFile {
    /// Repository-relative file path.
    pub path: String,
    /// SHA-256 object ID reported by `git lfs ls-files`.
    pub oid: String,
    /// True when the local working tree has the object (`*`), false when pointer-only (`-`).
    pub downloaded: bool,
    /// Optional human-readable size string from `git lfs ls-files -s`, if present.
    pub size: Option<String>,
}

/// A single remote file lock returned by `git lfs locks --json`.
///
/// Field-for-field mirror of `LfsLock` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsLock {
    /// Server-assigned lock identifier.
    pub id: String,
    /// Repository-relative path of the locked file.
    pub path: String,
    /// Owner display name reported by the server, if present.
    pub owner: Option<String>,
    /// ISO-8601 timestamp when the lock was created, if present.
    pub locked_at: Option<String>,
}

/// Local Git LFS installation status, tracking rules, and bounded tracked files.
///
/// Field-for-field mirror of `LfsStatusReport` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsStatusReport {
    /// Whether `git-lfs` is available on the host.
    pub installed: bool,
    /// Version string reported by `git lfs version` when installed.
    pub version: Option<String>,
    /// Tracking patterns reported by `git lfs track`.
    pub rules: Vec<LfsTrackRule>,
    /// Bounded list of tracked files from `git lfs ls-files` (at most [`MAX_LFS_FILES`]).
    pub files: Vec<LfsTrackedFile>,
    /// True when `git lfs ls-files` returned more than [`MAX_LFS_FILES`] entries.
    pub files_truncated: bool,
    /// Total number of tracked files parsed from `git lfs ls-files`.
    pub total_files: u32,
}

/// Remote Git LFS file locks returned on demand by `git lfs locks --json`.
///
/// Field-for-field mirror of `LfsLocksReport` in `src/lib/repos/lfs.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsLocksReport {
    /// Whether `git-lfs` is available on the host.
    pub installed: bool,
    /// Bounded list of remote file locks (at most [`MAX_LFS_LOCKS`]).
    pub locks: Vec<LfsLock>,
    /// True when `git lfs locks --json` returned more than [`MAX_LFS_LOCKS`] entries.
    pub truncated: bool,
    /// Total number of locks returned by `git lfs locks --json`.
    pub total: u32,
}

/// Validates that `oid` is an exact 64-character lowercase ASCII hexadecimal SHA-256 digest.
///
/// Rejects slashes, dots, uppercase hex, whitespace, or wrong lengths before any
/// filesystem path is constructed so malformed pointers cannot traverse directories.
pub fn validate_lfs_oid(oid: &str) -> Result<(), CommandError> {
    if oid.len() != 64 || !oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(CommandError::from(
            "Invalid Git LFS OID: expected 64 lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

/// Resolves `<git-common-dir>/lfs/objects/<aa>/<bb>/<oid>` for a repository or linked worktree.
///
/// Linked worktrees share `.git/lfs/objects` under the Git common directory rather than
/// their private `.git/worktrees/<name>` directory, so resolving through
/// [`resolve_git_common_dir`] ensures worktree previews find cached objects.
pub fn resolve_lfs_object_path(repo: &Path, oid: &str) -> Result<PathBuf, CommandError> {
    validate_lfs_oid(oid)?;
    let common_dir = resolve_git_common_dir(repo)?;
    Ok(common_dir
        .join("lfs")
        .join("objects")
        .join(&oid[0..2])
        .join(&oid[2..4])
        .join(oid))
}

/// Reads bounded local metadata (and optionally a [`FileBlob`]) for an LFS object.
///
/// Trust is validated via [`validate_repo_git_safe`], OIDs are validated strictly
/// before touching the filesystem, symlinks are refused, and reads are capped at
/// [`budget::MAX_FILE_BYTES`] both via metadata and `Read::take`.
pub fn read_lfs_object_preview(
    repo_path: &str,
    oid: &str,
    file_path: Option<&str>,
    include_blob: bool,
) -> Result<LfsObjectPreview, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    read_lfs_object_preview_in_repo(&repo, oid, file_path, include_blob)
}

/// Inner helper for [`read_lfs_object_preview`] operating on an already-validated repo root.
pub(crate) fn read_lfs_object_preview_in_repo(
    repo: &Path,
    oid: &str,
    file_path: Option<&str>,
    include_blob: bool,
) -> Result<LfsObjectPreview, CommandError> {
    let max_bytes = budget::MAX_FILE_BYTES;
    let object_path = resolve_lfs_object_path(repo, oid)?;

    let meta = match std::fs::symlink_metadata(&object_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LfsObjectPreview {
                oid: oid.to_string(),
                downloaded: false,
                size_bytes: None,
                oversize: false,
                max_bytes,
                blob: None,
            });
        }
        Err(err) => {
            return Err(CommandError::from(format!(
                "Cannot inspect local LFS object {}: {}",
                oid, err
            )));
        }
    };

    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CommandError::from(format!(
            "Refusing to read non-regular local LFS object {}",
            oid
        )));
    }

    let size = meta.len();
    if size > max_bytes {
        return Ok(LfsObjectPreview {
            oid: oid.to_string(),
            downloaded: true,
            size_bytes: Some(size),
            oversize: true,
            max_bytes,
            blob: None,
        });
    }

    if !include_blob {
        return Ok(LfsObjectPreview {
            oid: oid.to_string(),
            downloaded: true,
            size_bytes: Some(size),
            oversize: false,
            max_bytes,
            blob: None,
        });
    }

    let file = File::open(&object_path).map_err(|err| {
        CommandError::from(format!("Cannot open local LFS object {}: {}", oid, err))
    })?;
    let mut bytes = Vec::with_capacity((size as usize).min(max_bytes as usize));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| {
            CommandError::from(format!("Cannot read local LFS object {}: {}", oid, err))
        })?;

    if (bytes.len() as u64) > max_bytes {
        return Ok(LfsObjectPreview {
            oid: oid.to_string(),
            downloaded: true,
            size_bytes: Some(bytes.len() as u64),
            oversize: true,
            max_bytes,
            blob: None,
        });
    }

    let blob_path = file_path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(oid);
    let blob = build_file_blob(blob_path, &bytes, None);

    Ok(LfsObjectPreview {
        oid: oid.to_string(),
        downloaded: true,
        size_bytes: Some(bytes.len() as u64),
        oversize: false,
        max_bytes,
        blob: Some(blob),
    })
}

/// Builds the Git CLI argv for `git lfs pull`.
pub fn pull_argv() -> HostCommand {
    HostCommand::git(["lfs", "pull"])
}

/// Runs `git lfs pull` under the repository mutation lock and policy gate,
/// emitting start and completion [`RepoTaskProgressEvent`] updates.
pub fn run_pull_with<G, F>(
    repo_path: &str,
    operation_id: Option<&str>,
    guard_fn: G,
    on_progress: &mut F,
) -> Result<(crate::harness::PolicyVerdict, String), CommandError>
where
    G: FnOnce(&GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, CommandError>,
    F: FnMut(&RepoTaskProgressEvent),
{
    let repo = validate_repo(repo_path)?;
    let argv = pull_argv();
    let policy = guard_fn(&argv.line())?;
    let op_id = operation_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("lfs-pull")
        .to_string();

    on_progress(&RepoTaskProgressEvent {
        operation_id: op_id.clone(),
        kind: "lfs_pull".into(),
        phase: "pulling".into(),
        percent: None,
        bytes_done: None,
        bytes_total: None,
        files_done: None,
        files_total: None,
        message: "Pulling Git LFS objects...".into(),
        done: false,
        cancelled: false,
    });

    let repo_lock = repo_mutation_lock(&repo);
    let result = repo_lock
        .lock()
        .and_then(|_guard| git_text_network(&repo, &argv.args()));

    match result {
        Ok(output) => {
            on_progress(&RepoTaskProgressEvent {
                operation_id: op_id,
                kind: "lfs_pull".into(),
                phase: "done".into(),
                percent: Some(100),
                bytes_done: None,
                bytes_total: None,
                files_done: None,
                files_total: None,
                message: "Git LFS pull complete.".into(),
                done: true,
                cancelled: false,
            });
            Ok((policy, output))
        }
        Err(err) => {
            on_progress(&RepoTaskProgressEvent {
                operation_id: op_id,
                kind: "lfs_pull".into(),
                phase: "error".into(),
                percent: None,
                bytes_done: None,
                bytes_total: None,
                files_done: None,
                files_total: None,
                message: err.message().to_string(),
                done: true,
                cancelled: false,
            });
            Err(err)
        }
    }
}

/// Validates a Git LFS track/untrack glob pattern.
///
/// Rejects empty values, control characters, leading dashes or colons (which
/// could be parsed as flags or pathspec magic), absolute paths, and `..`
/// traversal segments.
pub fn validate_lfs_pattern(pattern: &str) -> Result<&str, CommandError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(CommandError::from("Git LFS pattern cannot be empty"));
    }
    if trimmed.len() > 512 {
        return Err(CommandError::from(
            "Git LFS pattern is too long (max 512 bytes)",
        ));
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(CommandError::from(
            "Git LFS pattern cannot contain control characters",
        ));
    }
    if trimmed.starts_with('-') || trimmed.starts_with(':') {
        return Err(CommandError::from(
            "Git LFS pattern cannot start with '-' or ':'",
        ));
    }
    if is_absolute_or_traversing(trimmed) {
        return Err(CommandError::from(
            "Git LFS pattern must be repository-relative and cannot contain '..'",
        ));
    }
    Ok(trimmed)
}

/// Validates a repository-relative file path for Git LFS locking commands.
///
/// Rejects empty values, control characters, leading dashes or colons,
/// absolute paths (Unix or Windows), and `..` traversal components.
pub fn validate_lfs_repo_path(path: &str) -> Result<&str, CommandError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::from("File path cannot be empty"));
    }
    if trimmed.len() > 4096 {
        return Err(CommandError::from("File path is too long (max 4096 bytes)"));
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(CommandError::from(
            "File path cannot contain control characters",
        ));
    }
    if trimmed.starts_with('-') || trimmed.starts_with(':') {
        return Err(CommandError::from("File path cannot start with '-' or ':'"));
    }
    if is_absolute_or_traversing(trimmed) {
        return Err(CommandError::from(
            "File path must be repository-relative and cannot contain '..'",
        ));
    }
    Ok(trimmed)
}

/// Validates a Git LFS lock identifier before passing it to `git lfs unlock --id`.
///
/// Rejects empty values, leading dashes, whitespace, control characters,
/// path separators, and `..` segments.
pub fn validate_lfs_lock_id(lock_id: &str) -> Result<&str, CommandError> {
    let trimmed = lock_id.trim();
    if trimmed.is_empty() {
        return Err(CommandError::from("Git LFS lock ID cannot be empty"));
    }
    if trimmed.len() > 128 {
        return Err(CommandError::from(
            "Git LFS lock ID is too long (max 128 bytes)",
        ));
    }
    if trimmed.starts_with('-') {
        return Err(CommandError::from("Git LFS lock ID cannot start with '-'"));
    }
    if trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(CommandError::from(
            "Invalid Git LFS lock ID: only letters, digits, '_', '-', '.', and ':' are allowed",
        ));
    }
    Ok(trimmed)
}

fn is_absolute_or_traversing(value: &str) -> bool {
    if value.starts_with('/') || value.starts_with('\\') {
        return true;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    if value.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }
    Path::new(value).components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

/// Builds the Git CLI argv for `git lfs version`.
pub fn version_argv() -> HostCommand {
    HostCommand::git(["lfs", "version"])
}

/// Builds the Git CLI argv for listing tracked patterns (`git lfs track`).
pub fn list_tracks_argv() -> HostCommand {
    HostCommand::git(["lfs", "track"])
}

/// Builds the Git CLI argv for listing tracked files (`git lfs ls-files -l -s`).
pub fn ls_files_argv() -> HostCommand {
    HostCommand::git(["lfs", "ls-files", "-l", "-s"])
}

/// Builds the Git CLI argv for `git lfs track [--lockable] -- <pattern>`.
pub fn track_argv(pattern: &str, lockable: bool) -> Result<HostCommand, CommandError> {
    let valid = validate_lfs_pattern(pattern)?;
    Ok(HostCommand::git(["lfs", "track"])
        .word_if(lockable, "--lockable")
        .word("--")
        .path(valid))
}

/// Builds the Git CLI argv for `git lfs untrack -- <pattern>`.
pub fn untrack_argv(pattern: &str) -> Result<HostCommand, CommandError> {
    let valid = validate_lfs_pattern(pattern)?;
    Ok(HostCommand::git(["lfs", "untrack", "--"]).path(valid))
}

/// Builds the Git CLI argv for `git lfs locks --json [--path=<path>]`.
pub fn locks_argv(path: Option<&str>) -> Result<HostCommand, CommandError> {
    let cmd = HostCommand::git(["lfs", "locks", "--json"]);
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(raw) => {
            let valid = validate_lfs_repo_path(raw)?;
            Ok(cmd.option_path("--path=", valid))
        }
        None => Ok(cmd),
    }
}

/// Builds the Git CLI argv for `git lfs lock -- <path>`.
pub fn lock_argv(path: &str) -> Result<HostCommand, CommandError> {
    let valid = validate_lfs_repo_path(path)?;
    Ok(HostCommand::git(["lfs", "lock", "--"]).path(valid))
}

/// Builds the Git CLI argv for `git lfs unlock [--force] (--id <id> | -- <path>)`.
pub fn unlock_argv(
    path: Option<&str>,
    id: Option<&str>,
    force: bool,
) -> Result<HostCommand, CommandError> {
    let trimmed_id = id.map(str::trim).filter(|v| !v.is_empty());
    let trimmed_path = path.map(str::trim).filter(|v| !v.is_empty());
    if let Some(raw_id) = trimmed_id {
        let valid_id = validate_lfs_lock_id(raw_id)?;
        return Ok(HostCommand::git(["lfs", "unlock"])
            .word_if(force, "--force")
            .text_for("--id", valid_id));
    }
    if let Some(raw_path) = trimmed_path {
        let valid_path = validate_lfs_repo_path(raw_path)?;
        return Ok(HostCommand::git(["lfs", "unlock"])
            .word_if(force, "--force")
            .word("--")
            .path(valid_path));
    }
    Err(CommandError::from(
        "Unlock requires either a file path or a lock ID",
    ))
}

/// Returns true when a `git lfs ...` failure indicates that `git-lfs` is not installed.
pub fn is_lfs_missing_error(err: &CommandError) -> bool {
    let msg = err.message().to_ascii_lowercase();
    msg.contains("is not a git command")
        || (msg.contains("git-lfs")
            && (msg.contains("not found")
                || msg.contains("no such file")
                || msg.contains("cannot spawn")))
}

fn is_unborn_head_error(err: &CommandError) -> bool {
    let msg = err.message().to_ascii_lowercase();
    msg.contains("ambiguous argument 'head'")
        || msg.contains("bad revision 'head'")
        || msg.contains("does not have any commits yet")
}

/// Parses the first non-empty version line from `git lfs version`.
pub fn parse_lfs_version(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToString::to_string)
}

/// Parses `git lfs track` output into structured [`LfsTrackRule`] entries.
///
/// Stops at `Listing excluded` so excluded patterns are not reported as tracked.
pub fn parse_lfs_track_rules(output: &str) -> Vec<LfsTrackRule> {
    let mut rules = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("listing excluded") {
            break;
        }
        if lower.starts_with("listing tracked") {
            continue;
        }
        let (without_lockable, lockable) = if line.contains("[lockable]") {
            (line.replace("[lockable]", "").trim().to_string(), true)
        } else {
            (line.to_string(), false)
        };
        if without_lockable.is_empty() {
            continue;
        }
        let (pattern, source) = if let Some(stripped) = without_lockable.strip_suffix(')') {
            if let Some((pat, src)) = stripped.rsplit_once(" (") {
                let pat = pat.trim();
                let src = src.trim();
                if !pat.is_empty() && !src.is_empty() {
                    (pat.to_string(), src.to_string())
                } else {
                    (without_lockable, ".gitattributes".to_string())
                }
            } else {
                (without_lockable, ".gitattributes".to_string())
            }
        } else {
            (without_lockable, ".gitattributes".to_string())
        };
        rules.push(LfsTrackRule {
            pattern,
            source,
            lockable,
        });
    }
    rules
}

fn looks_like_lfs_size(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(num) = parts.next() else {
        return false;
    };
    let Some(unit) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let numeric = num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && num.bytes().any(|b| b.is_ascii_digit());
    let valid_unit = matches!(
        unit,
        "B" | "KB" | "MB" | "GB" | "TB" | "PB" | "KiB" | "MiB" | "GiB" | "TiB"
    );
    numeric && valid_unit
}

/// Parses `git lfs ls-files -l -s` output, capping returned rows at `max_files`.
pub fn parse_lfs_ls_files(output: &str, max_files: usize) -> (Vec<LfsTrackedFile>, bool, u32) {
    let mut files = Vec::new();
    let mut total: u32 = 0;
    let mut truncated = false;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((oid, after_oid)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let after_oid = after_oid.trim_start();
        let Some((marker, rest)) = after_oid.split_once(char::is_whitespace) else {
            continue;
        };
        if marker != "*" && marker != "-" {
            continue;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let (path, size) = if let Some(stripped) = rest.strip_suffix(')') {
            if let Some((candidate_path, candidate_size)) = stripped.rsplit_once(" (") {
                if !candidate_path.trim().is_empty() && looks_like_lfs_size(candidate_size) {
                    (
                        candidate_path.trim().to_string(),
                        Some(candidate_size.trim().to_string()),
                    )
                } else {
                    (rest.to_string(), None)
                }
            } else {
                (rest.to_string(), None)
            }
        } else {
            (rest.to_string(), None)
        };

        total = total.saturating_add(1);
        if files.len() < max_files {
            files.push(LfsTrackedFile {
                path,
                oid: oid.to_string(),
                downloaded: marker == "*",
                size,
            });
        } else {
            truncated = true;
        }
    }

    (files, truncated, total)
}

#[derive(Deserialize)]
struct RawLfsLockOwner {
    name: Option<String>,
}

#[derive(Deserialize)]
struct RawLfsLock {
    id: String,
    path: String,
    #[serde(default)]
    owner: Option<RawLfsLockOwner>,
    #[serde(default)]
    locked_at: Option<String>,
}

/// Parses `git lfs locks --json` output, capping returned rows at `max_locks`.
pub fn parse_lfs_locks_json(
    output: &str,
    max_locks: usize,
) -> Result<(Vec<LfsLock>, bool, u32), CommandError> {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok((Vec::new(), false, 0));
    }
    let raw: Vec<RawLfsLock> = serde_json::from_str(trimmed)
        .map_err(|err| CommandError::from(format!("Failed to parse Git LFS locks JSON: {err}")))?;
    let total = u32::try_from(raw.len()).unwrap_or(u32::MAX);
    let truncated = raw.len() > max_locks;
    let locks = raw
        .into_iter()
        .take(max_locks)
        .map(|entry| LfsLock {
            id: entry.id,
            path: entry.path,
            owner: entry
                .owner
                .and_then(|o| o.name)
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty()),
            locked_at: entry
                .locked_at
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
        })
        .collect();
    Ok((locks, truncated, total))
}

/// Reads local Git LFS availability, tracking rules, and bounded tracked files.
///
/// Uses [`validate_repo_git_safe`] and local [`git_text`] calls so read-only
/// inspection works on inert repositories and never touches the network.
/// When `git-lfs` is not installed on the host, returns `installed: false`
/// cleanly instead of erroring.
pub fn read_lfs_status(repo_path: &str) -> Result<LfsStatusReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    read_lfs_status_in_repo(&repo)
}

/// Inner helper for [`read_lfs_status`] operating on an already-validated repo root.
pub(crate) fn read_lfs_status_in_repo(repo: &Path) -> Result<LfsStatusReport, CommandError> {
    let version_cmd = version_argv();
    let version_output = match git_text(repo, &version_cmd.args()) {
        Ok(text) => text,
        Err(err) if is_lfs_missing_error(&err) => {
            return Ok(LfsStatusReport {
                installed: false,
                version: None,
                rules: Vec::new(),
                files: Vec::new(),
                files_truncated: false,
                total_files: 0,
            });
        }
        Err(err) => return Err(err),
    };

    let version = parse_lfs_version(&version_output);

    let tracks_cmd = list_tracks_argv();
    let tracks_output = {
        // `git lfs track` installs git-lfs's hooks in the repository even when
        // it only lists, and opening a panel must not write to `.git/hooks`.
        let _no_hooks = set_for_git("GIT_LFS_TRACK_NO_INSTALL_HOOKS", "1");
        git_text(repo, &tracks_cmd.args())?
    };
    let rules = parse_lfs_track_rules(&tracks_output);

    let ls_cmd = ls_files_argv();
    let (files, files_truncated, total_files) = match git_text(repo, &ls_cmd.args()) {
        Ok(text) => parse_lfs_ls_files(&text, MAX_LFS_FILES),
        Err(err) if is_unborn_head_error(&err) => (Vec::new(), false, 0),
        Err(err) => return Err(err),
    };

    Ok(LfsStatusReport {
        installed: true,
        version,
        rules,
        files,
        files_truncated,
        total_files,
    })
}

/// Lists remote Git LFS file locks on demand via `git lfs locks --json`.
///
/// Needs a trusted repository, as the other commands that contact a remote do:
/// the endpoint and its credential helpers come from the repository. Returns
/// `installed: false` cleanly when `git-lfs` is unavailable on the host.
pub fn list_lfs_locks(repo_path: &str, path: Option<&str>) -> Result<LfsLocksReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let cmd = locks_argv(path)?;
    match git_text_network(&repo, &cmd.args()) {
        Ok(output) => {
            let (locks, truncated, total) = parse_lfs_locks_json(&output, MAX_LFS_LOCKS)?;
            Ok(LfsLocksReport {
                installed: true,
                locks,
                truncated,
                total,
            })
        }
        Err(err) if is_lfs_missing_error(&err) => Ok(LfsLocksReport {
            installed: false,
            locks: Vec::new(),
            truncated: false,
            total: 0,
        }),
        Err(err) => Err(err),
    }
}

/// Runs `git lfs track` under the repository mutation lock and policy gate.
pub fn run_track_with<G>(
    repo_path: &str,
    pattern: &str,
    lockable: bool,
    guard_fn: G,
) -> Result<(crate::harness::PolicyVerdict, String), CommandError>
where
    G: FnOnce(&GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let argv = track_argv(pattern, lockable)?;
    let policy = guard_fn(&argv.line())?;
    let repo_lock = repo_mutation_lock(&repo);
    let output = repo_lock
        .lock()
        .and_then(|_guard| git_text(&repo, &argv.args()))?;
    Ok((policy, output))
}

/// Runs `git lfs untrack` under the repository mutation lock and policy gate.
pub fn run_untrack_with<G>(
    repo_path: &str,
    pattern: &str,
    guard_fn: G,
) -> Result<(crate::harness::PolicyVerdict, String), CommandError>
where
    G: FnOnce(&GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let argv = untrack_argv(pattern)?;
    let policy = guard_fn(&argv.line())?;
    let repo_lock = repo_mutation_lock(&repo);
    let output = repo_lock
        .lock()
        .and_then(|_guard| git_text(&repo, &argv.args()))?;
    Ok((policy, output))
}

/// Runs `git lfs lock` under the repository mutation lock and policy gate.
pub fn run_lock_with<G>(
    repo_path: &str,
    path: &str,
    guard_fn: G,
) -> Result<(crate::harness::PolicyVerdict, String), CommandError>
where
    G: FnOnce(&GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let argv = lock_argv(path)?;
    let policy = guard_fn(&argv.line())?;
    let repo_lock = repo_mutation_lock(&repo);
    let output = repo_lock
        .lock()
        .and_then(|_guard| git_text_network(&repo, &argv.args()))?;
    Ok((policy, output))
}

/// Runs `git lfs unlock` under the repository mutation lock and policy gate.
pub fn run_unlock_with<G>(
    repo_path: &str,
    path: Option<&str>,
    id: Option<&str>,
    force: bool,
    guard_fn: G,
) -> Result<(crate::harness::PolicyVerdict, String), CommandError>
where
    G: FnOnce(&GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let argv = unlock_argv(path, id, force)?;
    let policy = guard_fn(&argv.line())?;
    let repo_lock = repo_mutation_lock(&repo);
    let output = repo_lock
        .lock()
        .and_then(|_guard| git_text_network(&repo, &argv.args()))?;
    Ok((policy, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;

    const VALID_OID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn init_repo(dir: &Path) {
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status_locked()
            .expect("git init");
        assert!(status.success());
    }

    #[test]
    fn validate_lfs_oid_rejects_malformed_and_traversal_inputs() {
        assert!(validate_lfs_oid(VALID_OID).is_ok());
        for bad in [
            "",
            "abc",
            &"A".repeat(64),
            &format!("../{}", "a".repeat(61)),
            &format!("{}/{}", "a".repeat(31), "b".repeat(32)),
            &format!("{}.{}", "a".repeat(31), "b".repeat(32)),
            &format!("g{}", "a".repeat(63)),
        ] {
            assert!(
                validate_lfs_oid(bad).is_err(),
                "expected invalid OID to fail: {bad}"
            );
        }
    }

    #[test]
    fn read_lfs_object_preview_reports_missing_and_valid_objects() {
        let dir = tempfile::TempDir::new().unwrap();
        init_repo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        // Missing object returns downloaded: false without erroring.
        let missing = read_lfs_object_preview_in_repo(&repo, VALID_OID, Some("a.png"), true)
            .expect("missing object should return metadata");
        assert!(!missing.downloaded);
        assert_eq!(missing.size_bytes, None);
        assert!(!missing.oversize);
        assert!(missing.blob.is_none());

        // Write a tiny 1x1 PNG into .git/lfs/objects/<aa>/<bb>/<oid>.
        let obj_path = resolve_lfs_object_path(&repo, VALID_OID).unwrap();
        fs::create_dir_all(obj_path.parent().unwrap()).unwrap();
        let png_bytes: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
        ];
        fs::write(&obj_path, png_bytes).unwrap();

        let present = read_lfs_object_preview_in_repo(&repo, VALID_OID, Some("hero.png"), true)
            .expect("present object should load");
        assert!(present.downloaded);
        assert_eq!(present.size_bytes, Some(png_bytes.len() as u64));
        assert!(!present.oversize);
        let blob = present.blob.expect("image blob should be returned");
        assert!(blob.is_image);
        assert_eq!(blob.mime, "image/png");
        assert!(blob.base64.is_some());
    }

    #[test]
    fn read_lfs_object_preview_flags_oversize_without_reading_blob() {
        let dir = tempfile::TempDir::new().unwrap();
        init_repo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        let obj_path = resolve_lfs_object_path(&repo, VALID_OID).unwrap();
        fs::create_dir_all(obj_path.parent().unwrap()).unwrap();
        let f = File::create(&obj_path).unwrap();
        f.set_len(budget::MAX_FILE_BYTES + 1).unwrap();

        let preview = read_lfs_object_preview_in_repo(&repo, VALID_OID, Some("huge.png"), true)
            .expect("oversize object should return metadata");
        assert!(preview.downloaded);
        assert!(preview.oversize);
        assert_eq!(preview.size_bytes, Some(budget::MAX_FILE_BYTES + 1));
        assert!(preview.blob.is_none());
    }

    #[test]
    fn validators_reject_leading_dashes_traversal_and_control_chars() {
        assert_eq!(validate_lfs_pattern("*.psd").unwrap(), "*.psd");
        assert_eq!(
            validate_lfs_pattern("assets/*.bin").unwrap(),
            "assets/*.bin"
        );
        for bad in [
            "",
            "   ",
            "--lockable",
            "-v",
            ":(top)*.psd",
            "../secret.bin",
            "assets/../../secret.bin",
            "/etc/passwd",
            "C:\\Windows\\file.bin",
            "*.psd\n*.png",
        ] {
            assert!(
                validate_lfs_pattern(bad).is_err(),
                "expected invalid pattern to fail: {bad:?}"
            );
        }

        assert_eq!(
            validate_lfs_repo_path("assets/hero.png").unwrap(),
            "assets/hero.png"
        );
        for bad in [
            "",
            "   ",
            "--force",
            "-f",
            ":(literal)a.png",
            "../escape.png",
            "a/../../b.png",
            "a\\..\\b.png",
            "/abs/path.png",
            "D:file.png",
            "bad\0path.png",
        ] {
            assert!(
                validate_lfs_repo_path(bad).is_err(),
                "expected invalid repo path to fail: {bad:?}"
            );
        }

        assert_eq!(validate_lfs_lock_id("12345").unwrap(), "12345");
        assert_eq!(
            validate_lfs_lock_id("lock_abc-1.2:3").unwrap(),
            "lock_abc-1.2:3"
        );
        for bad in [
            "", "  ", "--force", "-1", "../12", "12 34", "a/b", "a\\b", "12..34",
        ] {
            assert!(
                validate_lfs_lock_id(bad).is_err(),
                "expected invalid lock id to fail: {bad:?}"
            );
        }
    }

    #[test]
    fn argv_builders_compose_vouched_commands_and_enforce_validation() {
        let track = track_argv("*.psd", true).unwrap();
        assert!(track.vouched());
        assert_eq!(
            &*track.args(),
            &["lfs", "track", "--lockable", "--", "*.psd"]
        );

        let track_plain = track_argv("assets/*.glb", false).unwrap();
        assert!(track_plain.vouched());
        assert_eq!(
            &*track_plain.args(),
            &["lfs", "track", "--", "assets/*.glb"]
        );
        assert!(track_argv("--evil", false).is_err());

        let untrack = untrack_argv("*.psd").unwrap();
        assert!(untrack.vouched());
        assert_eq!(&*untrack.args(), &["lfs", "untrack", "--", "*.psd"]);
        assert!(untrack_argv("../bad").is_err());

        let locks_all = locks_argv(None).unwrap();
        assert_eq!(&*locks_all.args(), &["lfs", "locks", "--json"]);
        let locks_filtered = locks_argv(Some("assets/hero.png")).unwrap();
        assert_eq!(
            &*locks_filtered.args(),
            &["lfs", "locks", "--json", "--path=assets/hero.png"]
        );
        assert!(locks_argv(Some("../bad.png")).is_err());

        let lock = lock_argv("assets/hero.png").unwrap();
        assert!(lock.vouched());
        assert_eq!(&*lock.args(), &["lfs", "lock", "--", "assets/hero.png"]);

        let unlock_by_id = unlock_argv(None, Some("42"), true).unwrap();
        assert!(unlock_by_id.vouched());
        assert_eq!(
            &*unlock_by_id.args(),
            &["lfs", "unlock", "--force", "--id", "42"]
        );

        let unlock_by_path = unlock_argv(Some("assets/hero.png"), None, false).unwrap();
        assert!(unlock_by_path.vouched());
        assert_eq!(
            &*unlock_by_path.args(),
            &["lfs", "unlock", "--", "assets/hero.png"]
        );

        assert!(unlock_argv(None, None, false).is_err());
    }

    #[test]
    fn parsers_handle_track_rules_ls_files_truncation_and_locks_json() {
        assert_eq!(
            parse_lfs_version("git-lfs/3.5.1 (GitHub; linux amd64)\n"),
            Some("git-lfs/3.5.1 (GitHub; linux amd64)".to_string())
        );

        let track_out = "\
Listing tracked patterns
    *.psd (.gitattributes)
    assets/*.bin (assets/.gitattributes) [lockable]
Listing excluded patterns
    vendor/** (.gitattributes)
";
        let rules = parse_lfs_track_rules(track_out);
        assert_eq!(
            rules,
            vec![
                LfsTrackRule {
                    pattern: "*.psd".into(),
                    source: ".gitattributes".into(),
                    lockable: false,
                },
                LfsTrackRule {
                    pattern: "assets/*.bin".into(),
                    source: "assets/.gitattributes".into(),
                    lockable: true,
                },
            ]
        );

        let ls_out = format!(
            "{oid} * assets/hero (final).png (1.5 MB)\n{oid} - models/mesh.glb (42 B)\n{oid} * docs/spec.pdf\n",
            oid = VALID_OID
        );
        let (files, truncated, total) = parse_lfs_ls_files(&ls_out, 2);
        assert!(truncated);
        assert_eq!(total, 3);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "assets/hero (final).png");
        assert!(files[0].downloaded);
        assert_eq!(files[0].size.as_deref(), Some("1.5 MB"));
        assert_eq!(files[1].path, "models/mesh.glb");
        assert!(!files[1].downloaded);
        assert_eq!(files[1].size.as_deref(), Some("42 B"));

        let locks_json = r#"[
            {"id":"101","path":"assets/hero.png","owner":{"name":"Alice"},"locked_at":"2026-01-01T00:00:00Z"},
            {"id":"102","path":"models/mesh.glb","owner":{"name":""},"locked_at":null},
            {"id":"103","path":"audio/theme.wav"}
        ]"#;
        let (locks, locks_truncated, locks_total) = parse_lfs_locks_json(locks_json, 2).unwrap();
        assert!(locks_truncated);
        assert_eq!(locks_total, 3);
        assert_eq!(locks.len(), 2);
        assert_eq!(locks[0].id, "101");
        assert_eq!(locks[0].owner.as_deref(), Some("Alice"));
        assert_eq!(locks[1].id, "102");
        assert_eq!(locks[1].owner, None);
    }

    #[test]
    fn missing_binary_detection_and_read_lfs_status_fallback() {
        assert!(is_lfs_missing_error(&CommandError::from(
            "git: 'lfs' is not a git command. See 'git --help'."
        )));
        assert!(is_lfs_missing_error(&CommandError::from(
            "git-lfs: command not found"
        )));
        assert!(!is_lfs_missing_error(&CommandError::from(
            "fatal: not a git repository"
        )));

        let dir = tempfile::TempDir::new().unwrap();
        init_repo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        // On hosts without git-lfs, read_lfs_status_in_repo must cleanly return installed: false.
        // On hosts with git-lfs installed, it must return installed: true with a version string.
        let report = read_lfs_status_in_repo(&repo).expect("read_lfs_status must not fail");
        if report.installed {
            assert!(report.version.is_some());
        } else {
            assert_eq!(report.version, None);
            assert!(report.rules.is_empty());
            assert!(report.files.is_empty());
            assert!(!report.files_truncated);
            assert_eq!(report.total_files, 0);
        }
    }

    #[test]
    fn read_lfs_status_repeated_runs_on_fixture_repo() {
        let dir = tempfile::TempDir::new().unwrap();
        init_repo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        let mut durations_ms = Vec::with_capacity(5);
        let mut installed_flag = None;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let report = read_lfs_status_in_repo(&repo).expect("read_lfs_status should succeed");
            durations_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            if let Some(prev) = installed_flag {
                assert_eq!(prev, report.installed);
            } else {
                installed_flag = Some(report.installed);
            }
        }

        durations_ms.sort_by(|a, b| a.total_cmp(b));
        let min = durations_ms[0];
        let median = durations_ms[2];
        let max = durations_ms[4];
        println!(
            "read_lfs_status 5-run timing (installed={:?}): median={:.2}ms min={:.2}ms max={:.2}ms spread={:.2}ms samples={:?}",
            installed_flag,
            median,
            min,
            max,
            max - min,
            durations_ms
        );
        assert_eq!(durations_ms.len(), 5);
    }
}
