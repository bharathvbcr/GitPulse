//! Quarantined tree materialization for Study 007 patch fusion.
//!
//! Uses [`crate::engine::object_quarantine::ObjectQuarantine`] (`merge_tree`
//! and `open_stream`) plus a quarantine-scoped temporary index so fused trees
//! and blobs are computed with zero bytes written to the main repository's
//! object database, index, refs, or working tree.

use crate::engine::git_cli::resolve_git_common_dir;
use crate::engine::object_quarantine::{MergeOutcome, ObjectQuarantine};
use crate::engine::research_patch_fusion::atoms::{apply_atoms_to_content, EditAtom};
use crate::engine::research_patch_fusion::{require_runtime_flag, FusionError};
use crate::procguard::LockedSpawn;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Result of folding candidate commits/trees via `ObjectQuarantine::open_stream`
/// (`git merge-tree --stdin --write-tree`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantinedMergeResult {
    /// Merged tree OID written inside the quarantine (valid only while the
    /// owning quarantine lives, or equal to an existing tree OID).
    pub tree_oid: Option<String>,
    /// True when every pairwise merge step succeeded cleanly.
    pub clean: bool,
    /// Conflicted paths reported by `git merge-tree` when `clean == false`.
    pub conflict_paths: Vec<String>,
    /// Number of `merge-tree` steps executed.
    pub steps: usize,
}

/// A fused tree materialized inside an [`ObjectQuarantine`].
///
/// Holding this value keeps the quarantine directory alive so optional
/// detached-scratch verification can check out `tree_oid` without writing to
/// the main repository ODB. Dropping this value deletes the quarantine.
#[derive(Debug)]
pub struct QuarantinedMaterialization {
    pub tree_oid: String,
    pub files_written: usize,
    pub files_deleted: usize,
    quarantine: ObjectQuarantine,
    repo_objects: PathBuf,
}

impl QuarantinedMaterialization {
    /// Path to the scratch `GIT_OBJECT_DIRECTORY` owning `tree_oid`.
    pub fn quarantine_dir(&self) -> &Path {
        self.quarantine.path()
    }

    /// Path to the main repository's read-only `objects` directory used as
    /// `GIT_ALTERNATE_OBJECT_DIRECTORIES`.
    pub fn repo_objects_dir(&self) -> &Path {
        &self.repo_objects
    }
}

/// Sequentially merges two or more candidate commits/trees sharing `base_oid`
/// inside a single [`ObjectQuarantine`] via [`ObjectQuarantine::open_stream`].
///
/// Refuses to run unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is set.
pub fn merge_candidates_quarantined(
    repo: &Path,
    base_oid: &str,
    candidate_oids: &[String],
    timeout: Duration,
) -> Result<QuarantinedMergeResult, FusionError> {
    require_runtime_flag()?;
    merge_candidates_quarantined_unchecked(repo, base_oid, candidate_oids, timeout)
}

pub(crate) fn merge_candidates_quarantined_unchecked(
    repo: &Path,
    base_oid: &str,
    candidate_oids: &[String],
    timeout: Duration,
) -> Result<QuarantinedMergeResult, FusionError> {
    if candidate_oids.is_empty() {
        return Err(FusionError::InvalidCandidateSet(
            "no candidate OIDs provided for quarantined merge".to_string(),
        ));
    }
    if candidate_oids.len() == 1 {
        let tree = resolve_tree_oid(repo, &candidate_oids[0])?;
        return Ok(QuarantinedMergeResult {
            tree_oid: Some(tree),
            clean: true,
            conflict_paths: Vec::new(),
            steps: 0,
        });
    }

    let deadline = Instant::now() + timeout;
    let mut stream = ObjectQuarantine::open_stream(repo, deadline)
        .map_err(|e| FusionError::Quarantine(e.to_string()))?;

    let mut current = candidate_oids[0].clone();
    let mut steps = 0usize;

    for next in candidate_oids.iter().skip(1) {
        steps += 1;
        match stream
            .merge_tree_with_base(Some(base_oid), &current, next, deadline)
            .map_err(|e| FusionError::Quarantine(e.to_string()))?
        {
            MergeOutcome::Clean { tree } => {
                current = tree;
            }
            MergeOutcome::Conflicted { paths, .. } => {
                return Ok(QuarantinedMergeResult {
                    tree_oid: None,
                    clean: false,
                    conflict_paths: paths,
                    steps,
                });
            }
        }
    }

    Ok(QuarantinedMergeResult {
        tree_oid: Some(current),
        clean: true,
        conflict_paths: Vec::new(),
        steps,
    })
}

/// Materializes a set of ECF-selected non-overlapping [`EditAtom`]s onto
/// `base_oid` inside a fresh [`ObjectQuarantine`].
///
/// Base file contents are read read-only from the repository; all synthesized
/// blobs, the temporary index, and the resulting tree object live strictly
/// inside the quarantine directory and vanish on drop.
pub fn materialize_fused_atoms_quarantined(
    repo: &Path,
    base_oid: &str,
    selected_by_path: &BTreeMap<String, Vec<EditAtom>>,
) -> Result<QuarantinedMaterialization, FusionError> {
    require_runtime_flag()?;
    materialize_fused_atoms_quarantined_unchecked(repo, base_oid, selected_by_path)
}

pub(crate) fn materialize_fused_atoms_quarantined_unchecked(
    repo: &Path,
    base_oid: &str,
    selected_by_path: &BTreeMap<String, Vec<EditAtom>>,
) -> Result<QuarantinedMaterialization, FusionError> {
    let quarantine =
        ObjectQuarantine::new(repo).map_err(|e| FusionError::Quarantine(e.to_string()))?;
    let common_dir =
        resolve_git_common_dir(repo).map_err(|e| FusionError::Quarantine(e.into_message()))?;
    let repo_objects = common_dir.join("objects");
    let alternates = std::env::join_paths([&repo_objects])
        .map_err(|e| FusionError::Quarantine(format!("alternates: {e}")))?;
    let temp_index = quarantine.path().join("fusion.index");

    // Seed the quarantine-only index from `base_oid`.
    run_quarantined_git(
        repo,
        &["read-tree", base_oid],
        quarantine.path(),
        &alternates,
        Some(&temp_index),
        None,
    )?;

    let mut files_written = 0usize;
    let mut files_deleted = 0usize;

    for (path, atoms) in selected_by_path {
        let is_new = atoms.iter().any(|a| a.is_new_file);
        let base_content = if is_new {
            None
        } else {
            read_blob_at_revision(repo, base_oid, path)?
        };

        let updated = apply_atoms_to_content(path, base_content.as_deref(), atoms)?;
        match updated {
            None => {
                run_quarantined_git(
                    repo,
                    &["update-index", "--force-remove", "--", path],
                    quarantine.path(),
                    &alternates,
                    Some(&temp_index),
                    None,
                )?;
                files_deleted += 1;
            }
            Some(new_text) => {
                let blob_oid = run_quarantined_git(
                    repo,
                    &["hash-object", "-w", "--stdin"],
                    quarantine.path(),
                    &alternates,
                    None,
                    Some(new_text.as_bytes()),
                )?;
                let blob_oid = blob_oid.trim().to_string();
                let mode = atoms
                    .iter()
                    .find_map(|a| a.file_mode.clone())
                    .or_else(|| read_file_mode_at_revision(repo, base_oid, path))
                    .unwrap_or_else(|| "100644".to_string());
                let cacheinfo = format!("{mode},{blob_oid},{path}");
                run_quarantined_git(
                    repo,
                    &["update-index", "--add", "--cacheinfo", &cacheinfo],
                    quarantine.path(),
                    &alternates,
                    Some(&temp_index),
                    None,
                )?;
                files_written += 1;
            }
        }
    }

    let tree_oid = run_quarantined_git(
        repo,
        &["write-tree"],
        quarantine.path(),
        &alternates,
        Some(&temp_index),
        None,
    )?
    .trim()
    .to_string();

    Ok(QuarantinedMaterialization {
        tree_oid,
        files_written,
        files_deleted,
        quarantine,
        repo_objects,
    })
}

/// Resolves the tree OID for a commit or tree object read-only.
pub fn resolve_tree_oid(repo: &Path, rev: &str) -> Result<String, FusionError> {
    let spec = format!("{rev}^{{tree}}");
    let output = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "--verify", &spec])
        .output_locked()
        .map_err(|e| FusionError::Quarantine(format!("failed to spawn git rev-parse: {e}")))?;
    if !output.status.success() {
        return Err(FusionError::Quarantine(format!(
            "git rev-parse {spec} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn read_blob_at_revision(
    repo: &Path,
    rev: &str,
    path: &str,
) -> Result<Option<String>, FusionError> {
    let spec = format!("{rev}:{path}");
    let output = Command::new("git")
        .current_dir(repo)
        .args(["cat-file", "-p", &spec])
        .output_locked()
        .map_err(|e| FusionError::Quarantine(format!("failed to spawn git cat-file: {e}")))?;
    if !output.status.success() {
        return Ok(None);
    }
    let text =
        String::from_utf8(output.stdout).map_err(|_| FusionError::AtomApplicationConflict {
            path: path.to_string(),
            detail: "base file is not valid UTF-8".to_string(),
        })?;
    Ok(Some(text))
}

fn read_file_mode_at_revision(repo: &Path, rev: &str, path: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", rev, "--", path])
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .map(ToString::to_string)
}

pub(crate) fn run_quarantined_git(
    repo: &Path,
    args: &[&str],
    quarantine_dir: &Path,
    alternates: &OsString,
    index_file: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
) -> Result<String, FusionError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args(args)
        .env("GIT_OBJECT_DIRECTORY", quarantine_dir)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternates)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(index) = index_file {
        cmd.env("GIT_INDEX_FILE", index);
    }
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd
        .spawn_locked()
        .map_err(|e| FusionError::Quarantine(format!("failed to spawn git {:?}: {e}", args)))?;

    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes).map_err(|e| {
                FusionError::Quarantine(format!("failed writing stdin to git {:?}: {e}", args))
            })?;
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| FusionError::Quarantine(format!("failed waiting for git {:?}: {e}", args)))?;
    if !output.status.success() {
        return Err(FusionError::Quarantine(format!(
            "git {:?} failed (status {:?}): {}",
            args,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
