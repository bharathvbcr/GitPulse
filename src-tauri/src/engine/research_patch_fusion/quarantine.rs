// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Quarantined tree materialization for Study 007 patch fusion.
//!
//! Uses [`crate::engine::object_quarantine::ObjectQuarantine`] (`merge_tree`
//! and `open_stream`) plus a quarantine-scoped temporary index so fused trees
//! and blobs are computed with zero bytes written to the main repository's
//! object database, index, refs, or working tree.

use crate::engine::git_cli::{git_captured, git_captured_quarantined, resolve_git_common_dir};
use crate::engine::object_quarantine::{parse_merge_tree_output, MergeOutcome, ObjectQuarantine};
use crate::engine::process::DEFAULT_TIMEOUT;
use crate::engine::research_patch_fusion::atoms::{apply_atoms_to_content, EditAtom};
use crate::engine::research_patch_fusion::{require_runtime_flag, FusionError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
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

/// Result of folding candidate commits/trees via `ObjectQuarantine::open_stream`
/// while retaining the owning [`ObjectQuarantine`] so optional scratch
/// verification can check out `result.tree_oid` without mutating the main ODB.
#[derive(Debug)]
pub struct RetainedQuarantinedMerge {
    pub result: QuarantinedMergeResult,
    quarantine: Option<ObjectQuarantine>,
}

impl RetainedQuarantinedMerge {
    /// Path to the scratch `GIT_OBJECT_DIRECTORY` owning `result.tree_oid`,
    /// if a stream quarantine was created.
    pub fn quarantine_dir(&self) -> Option<&Path> {
        self.quarantine.as_ref().map(ObjectQuarantine::path)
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

/// Same as [`merge_candidates_quarantined`], but retains the underlying
/// [`ObjectQuarantine`] handle until the returned value is dropped so callers
/// can check out the merged tree into a detached scratch worktree.
///
/// Refuses to run unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is set.
pub fn merge_candidates_quarantined_retained(
    repo: &Path,
    base_oid: &str,
    candidate_oids: &[String],
    timeout: Duration,
) -> Result<RetainedQuarantinedMerge, FusionError> {
    require_runtime_flag()?;
    merge_candidates_quarantined_retained_unchecked(repo, base_oid, candidate_oids, timeout)
}

pub(crate) fn merge_candidates_quarantined_unchecked(
    repo: &Path,
    base_oid: &str,
    candidate_oids: &[String],
    timeout: Duration,
) -> Result<QuarantinedMergeResult, FusionError> {
    Ok(
        merge_candidates_quarantined_retained_unchecked(repo, base_oid, candidate_oids, timeout)?
            .result,
    )
}

pub(crate) fn merge_candidates_quarantined_retained_unchecked(
    repo: &Path,
    base_oid: &str,
    candidate_oids: &[String],
    timeout: Duration,
) -> Result<RetainedQuarantinedMerge, FusionError> {
    if candidate_oids.is_empty() {
        return Err(FusionError::InvalidCandidateSet(
            "no candidate OIDs provided for quarantined merge".to_string(),
        ));
    }
    if candidate_oids.len() == 1 {
        let tree = resolve_tree_oid(repo, &candidate_oids[0])?;
        return Ok(RetainedQuarantinedMerge {
            result: QuarantinedMergeResult {
                tree_oid: Some(tree),
                clean: true,
                conflict_paths: Vec::new(),
                steps: 0,
            },
            quarantine: None,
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
                return Ok(RetainedQuarantinedMerge {
                    result: QuarantinedMergeResult {
                        tree_oid: None,
                        clean: false,
                        conflict_paths: paths,
                        steps,
                    },
                    quarantine: None,
                });
            }
        }
    }

    let quarantine = stream.into_quarantine();
    Ok(RetainedQuarantinedMerge {
        result: QuarantinedMergeResult {
            tree_oid: Some(current),
            clean: true,
            conflict_paths: Vec::new(),
            steps,
        },
        quarantine: Some(quarantine),
    })
}

/// Sequentially merges two or more candidate commit/tree OIDs sharing `base_oid`
/// inside a caller-owned [`ObjectQuarantine`].
///
/// Unlike [`merge_candidates_quarantined_retained`], this reuses `quarantine`
/// directly so ephemeral tree OIDs synthesized into `quarantine` for dirty
/// worktrees are visible to `git merge-tree --write-tree` without writing a
/// single byte to the main repository object database.
///
/// Refuses to run unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is set.
pub fn merge_trees_in_shared_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsString,
    base_oid: &str,
    candidate_trees: &[String],
    timeout: Duration,
) -> Result<QuarantinedMergeResult, FusionError> {
    require_runtime_flag()?;
    if candidate_trees.is_empty() {
        return Err(FusionError::InvalidCandidateSet(
            "no candidate tree OIDs provided for quarantined merge".to_string(),
        ));
    }
    if candidate_trees.len() == 1 {
        return Ok(QuarantinedMergeResult {
            tree_oid: Some(candidate_trees[0].clone()),
            clean: true,
            conflict_paths: Vec::new(),
            steps: 0,
        });
    }

    let mut current = candidate_trees[0].clone();
    let mut steps = 0usize;

    for next in candidate_trees.iter().skip(1) {
        steps += 1;
        let run = git_captured_quarantined(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                "-z",
                "--merge-base",
                base_oid,
                &current,
                next,
            ],
            quarantine.path(),
            alternates,
            None,
            None,
            timeout,
        )
        .map_err(|e| FusionError::Quarantine(e.into_message()))?;
        let run = run
            .require_complete("git merge-tree")
            .map_err(|e| FusionError::Quarantine(e.into_message()))?;
        let outcome = parse_merge_tree_output(
            &run.stdout,
            run.status_code,
            &String::from_utf8_lossy(&run.stderr),
        )
        .map_err(|e| FusionError::Quarantine(e.to_string()))?;

        match outcome {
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
    let run = git_captured(repo, &["rev-parse", "--verify", &spec]).map_err(|e| {
        FusionError::Quarantine(format!("git rev-parse {spec}: {}", e.into_message()))
    })?;
    if !run.success {
        return Err(FusionError::Quarantine(format!(
            "git rev-parse {spec} failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    let run = run
        .require_complete("git rev-parse")
        .map_err(|e| FusionError::Quarantine(e.into_message()))?;
    Ok(String::from_utf8_lossy(&run.stdout).trim().to_string())
}

fn read_blob_at_revision(
    repo: &Path,
    rev: &str,
    path: &str,
) -> Result<Option<String>, FusionError> {
    let spec = format!("{rev}:{path}");
    let run = git_captured(repo, &["cat-file", "-p", &spec]).map_err(|e| {
        FusionError::Quarantine(format!("git cat-file {spec}: {}", e.into_message()))
    })?;
    if !run.success {
        return Ok(None);
    }
    let run = run
        .require_complete("git cat-file")
        .map_err(|e| FusionError::Quarantine(e.into_message()))?;
    let text = String::from_utf8(run.stdout).map_err(|_| FusionError::AtomApplicationConflict {
        path: path.to_string(),
        detail: "base file is not valid UTF-8".to_string(),
    })?;
    Ok(Some(text))
}

fn read_file_mode_at_revision(repo: &Path, rev: &str, path: &str) -> Option<String> {
    let run = git_captured(repo, &["ls-tree", rev, "--", path]).ok()?;
    if !run.success {
        return None;
    }
    let run = run.require_complete("git ls-tree").ok()?;
    let stdout = String::from_utf8_lossy(&run.stdout);
    stdout
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .map(ToString::to_string)
}

/// Runs git with its object writes redirected into `quarantine_dir` (and,
/// when given, its index at `index_file`) through the git seam
/// ([`git_captured_quarantined`]): the same trust check, spawn gate, pinned
/// config, deadline and output caps as every other git child.
pub(crate) fn run_quarantined_git(
    repo: &Path,
    args: &[&str],
    quarantine_dir: &Path,
    alternates: &OsString,
    index_file: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
) -> Result<String, FusionError> {
    let run = git_captured_quarantined(
        repo,
        args,
        quarantine_dir,
        alternates,
        index_file,
        stdin_bytes,
        DEFAULT_TIMEOUT,
    )
    .map_err(|e| {
        FusionError::Quarantine(format!(
            "failed to run git {:?}: {}",
            args,
            e.into_message()
        ))
    })?;
    if !run.success {
        return Err(FusionError::Quarantine(format!(
            "git {:?} failed (status {}): {}",
            args,
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    let run = run
        .require_complete("git (quarantined)")
        .map_err(|e| FusionError::Quarantine(e.into_message()))?;
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}
