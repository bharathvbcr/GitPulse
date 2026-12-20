// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded local Git LFS object preview reader and inline `git lfs pull` runner.
//!
//! Reads cached LFS objects directly from `<git-common-dir>/lfs/objects/<aa>/<bb>/<oid>`
//! without adding a parallel native batch client, capping all reads at
//! [`budget::MAX_FILE_BYTES`] and rejecting malformed OIDs before touching the filesystem.

use crate::engine::budget;
use crate::engine::git_cli::{
    git_text_network, resolve_git_common_dir, validate_repo, validate_repo_git_safe,
};
use crate::engine::git_reader::{build_file_blob, FileBlob};
use crate::engine::git_writer::repo_mutation_lock;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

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
pub fn pull_argv() -> Vec<String> {
    vec!["lfs".into(), "pull".into()]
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
    G: FnOnce(&[&str]) -> Result<crate::harness::PolicyVerdict, CommandError>,
    F: FnMut(&RepoTaskProgressEvent),
{
    let repo = validate_repo(repo_path)?;
    let argv = pull_argv();
    let mut judged_argv = Vec::with_capacity(argv.len() + 1);
    judged_argv.push("git");
    judged_argv.extend(argv.iter().map(String::as_str));
    let policy = guard_fn(&judged_argv)?;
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
    let _guard = repo_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let result = git_text_network(&repo, &refs);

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
}
