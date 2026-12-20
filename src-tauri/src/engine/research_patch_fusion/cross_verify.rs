// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opt-in cross-candidate test transfer matrix following CodeT
//! (`arXiv:2207.10397`) and SWEPatchTest (`arXiv:2610.18004`).
//!
//! Single-reference tests achieve only 9.21% Joint Validation Rate across
//! candidate patches (SWEPatchTest). Cross-candidate verification extracts
//! added or modified test hunks from every candidate, checks out each
//! candidate (and the fused tree) into a detached scratch worktree whose
//! `Drop` guard always cleans up the directory, overlays peer test hunks, and
//! executes the caller-supplied [`CrossCandidateVerifier`] (following the
//! `CandidateVerifier` pattern in `engine::merge_tree`).
//!
//! Execution is strictly opt-in: callers must set
//! `WAYLODE_RESEARCH_PATCH_FUSION=1` AND pass an explicitly trusted
//! [`TrustPolicy`].

use crate::engine::git_cli::resolve_git_common_dir;
use crate::engine::research_patch_fusion::atoms::{
    apply_atoms_to_content, extract_test_atoms, CandidatePatch, EditAtom,
};
use crate::engine::research_patch_fusion::quarantine::run_quarantined_git;
use crate::engine::research_patch_fusion::{require_runtime_flag, FusionError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Verifier callback following `engine::merge_tree::CandidateVerifier`:
/// receives the detached scratch checkout path and the candidate/tree ID,
/// returning `Ok(())` when verification passes or `Err(reason)` on failure.
pub type CrossCandidateVerifier<'a> = dyn FnMut(&Path, &str) -> Result<(), String> + 'a;

/// Explicit opt-in trust gate required before running any candidate tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustPolicy {
    /// Caller asserts the repository has been explicitly trusted by the user.
    pub explicitly_trusted: bool,
    /// Caller explicitly opts into executing test commands in scratch worktrees.
    pub allow_test_execution: bool,
}

impl TrustPolicy {
    /// Returns `Ok(())` only when both trust flags are explicitly enabled.
    pub fn require_trusted(&self, repo: &Path) -> Result<(), FusionError> {
        if !self.explicitly_trusted || !self.allow_test_execution {
            return Err(FusionError::UntrustedRepository(format!(
                "repository {} is not explicitly opted into cross-candidate test execution",
                repo.display()
            )));
        }
        Ok(())
    }
}

/// One cell `(solution_id, test_suite_id)` in the CodeT dual execution matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestTransferCell {
    pub solution_id: String,
    pub test_suite_id: String,
    pub passed: bool,
    pub detail: Option<String>,
}

/// Ranked row for one candidate solution (or fused tree) in the dual execution matrix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DualExecutionRow {
    pub solution_id: String,
    pub tree_oid: String,
    pub base_passed: bool,
    pub peer_tests_passed: usize,
    pub peer_tests_total: usize,
    pub cluster_size: usize,
    /// CodeT dual execution agreement score (`cluster_size * total_passed_suites`).
    pub dual_agreement_score: f64,
    pub cells: Vec<TestTransferCell>,
}

/// Full CodeT dual execution agreement matrix across candidates and extracted peer tests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DualExecutionMatrix {
    pub test_suite_ids: Vec<String>,
    pub rows: Vec<DualExecutionRow>,
    pub top_ranked_solution_id: Option<String>,
}

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII detached scratch checkout directory that cleans itself up on `Drop`.
///
/// Materializes a tree OID into a private temporary directory using a
/// scratch `GIT_INDEX_FILE` and `git checkout-index`, so neither the main
/// repository's `.git/worktrees/`, refs, index, nor active checkout are ever
/// touched.
#[derive(Debug)]
pub struct ScratchWorktreeGuard {
    root_dir: PathBuf,
    worktree_dir: PathBuf,
}

impl ScratchWorktreeGuard {
    /// Checks out `tree_or_commit_oid` into a fresh detached scratch directory.
    /// When `extra_object_dir` is `Some`, reads quarantined objects from it
    /// alongside the main repository's `objects` directory.
    pub fn checkout(
        repo: &Path,
        tree_or_commit_oid: &str,
        extra_object_dir: Option<&Path>,
    ) -> Result<Self, FusionError> {
        let common_dir = resolve_git_common_dir(repo)
            .map_err(|e| FusionError::Verification(e.into_message()))?;
        let repo_objects = common_dir.join("objects");

        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        let root_dir =
            std::env::temp_dir().join(format!("waylode-patch-fusion-scratch-{pid}-{nanos}-{seq}"));
        let worktree_dir = root_dir.join("worktree");
        let index_file = root_dir.join("scratch.index");

        std::fs::create_dir_all(&worktree_dir).map_err(|e| {
            FusionError::Verification(format!(
                "failed to create scratch directory {}: {e}",
                worktree_dir.display()
            ))
        })?;

        let guard = Self {
            root_dir,
            worktree_dir,
        };

        let obj_dir = extra_object_dir.unwrap_or(&repo_objects);
        let alternates = std::env::join_paths([&repo_objects])
            .map_err(|e| FusionError::Verification(format!("alternates: {e}")))?;

        run_quarantined_git(
            repo,
            &["read-tree", tree_or_commit_oid],
            obj_dir,
            &alternates,
            Some(&index_file),
            None,
        )?;

        let mut prefix = guard.worktree_dir.to_string_lossy().into_owned();
        if !prefix.ends_with(std::path::MAIN_SEPARATOR) {
            prefix.push(std::path::MAIN_SEPARATOR);
        }
        let prefix_arg = format!("--prefix={prefix}");
        run_quarantined_git(
            repo,
            &["checkout-index", "-a", "-f", &prefix_arg],
            obj_dir,
            &alternates,
            Some(&index_file),
            None,
        )?;

        Ok(guard)
    }

    /// Path to the checked-out detached scratch worktree.
    pub fn path(&self) -> &Path {
        &self.worktree_dir
    }

    /// Overlays test [`EditAtom`]s from a peer candidate onto this scratch
    /// worktree so peer tests can be executed against this candidate's code.
    pub fn apply_test_overlay(&self, test_atoms: &[EditAtom]) -> Result<(), FusionError> {
        let mut by_path: BTreeMap<String, Vec<EditAtom>> = BTreeMap::new();
        for atom in test_atoms {
            by_path
                .entry(atom.path.clone())
                .or_default()
                .push(atom.clone());
        }

        for (rel_path, atoms) in by_path {
            let full_path = safe_join_scratch(&self.worktree_dir, &rel_path)?;
            let existing = if full_path.is_file() {
                Some(std::fs::read_to_string(&full_path).map_err(|e| {
                    FusionError::Verification(format!("failed reading {rel_path}: {e}"))
                })?)
            } else {
                None
            };

            match apply_atoms_to_content(&rel_path, existing.as_deref(), &atoms) {
                Ok(None) => {
                    if full_path.exists() {
                        let _ = std::fs::remove_file(&full_path);
                    }
                }
                Ok(Some(updated)) => {
                    if let Some(parent) = full_path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            FusionError::Verification(format!(
                                "failed creating parent dir for {rel_path}: {e}"
                            ))
                        })?;
                    }
                    std::fs::write(&full_path, updated).map_err(|e| {
                        FusionError::Verification(format!("failed writing {rel_path}: {e}"))
                    })?;
                }
                Err(FusionError::AtomApplicationConflict { .. })
                    if atoms_already_present(existing.as_deref(), &atoms) =>
                {
                    // The candidate (or fused tree) already contains this peer's
                    // exact test lines; keep the file as-is so the peer test runs.
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

impl Drop for ScratchWorktreeGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root_dir);
    }
}

/// Runs the CodeT / SWEPatchTest cross-candidate test transfer matrix.
///
/// Each entry in `solution_trees` is `(solution_id, tree_oid, optional_quarantine_dir)`.
/// Candidate test hunks are extracted from `candidates` via `dc_glob::test_paths::is_test_path`.
/// Every checkout occurs in a detached [`ScratchWorktreeGuard`] cleaned on drop.
pub fn run_cross_verification(
    repo: &Path,
    trust: TrustPolicy,
    candidates: &[CandidatePatch],
    solution_trees: &[(String, String, Option<PathBuf>)],
    verifier: &mut CrossCandidateVerifier<'_>,
) -> Result<DualExecutionMatrix, FusionError> {
    require_runtime_flag()?;
    run_cross_verification_unchecked(repo, trust, candidates, solution_trees, verifier)
}

pub(crate) fn run_cross_verification_unchecked(
    repo: &Path,
    trust: TrustPolicy,
    candidates: &[CandidatePatch],
    solution_trees: &[(String, String, Option<PathBuf>)],
    verifier: &mut CrossCandidateVerifier<'_>,
) -> Result<DualExecutionMatrix, FusionError> {
    trust.require_trusted(repo)?;

    // Collect peer test suites (every candidate that added/modified test files).
    let mut peer_suites: Vec<(String, Vec<EditAtom>)> = Vec::new();
    for cand in candidates {
        let tests = extract_test_atoms(&cand.atoms);
        if !tests.is_empty() {
            peer_suites.push((format!("tests:{}", cand.candidate_id), tests));
        }
    }

    let mut test_suite_ids = vec!["base".to_string()];
    test_suite_ids.extend(peer_suites.iter().map(|(id, _)| id.clone()));

    struct RawVerificationRow {
        solution_id: String,
        tree_oid: String,
        base_passed: bool,
        peer_passed: usize,
        peer_total: usize,
        pass_signature: Vec<bool>,
        cells: Vec<TestTransferCell>,
    }

    let mut raw_rows: Vec<RawVerificationRow> = Vec::new();

    for (solution_id, tree_oid, quarantine_dir) in solution_trees {
        let mut cells = Vec::with_capacity(test_suite_ids.len());
        let mut pass_signature = Vec::with_capacity(test_suite_ids.len());

        // 1. Run base suite in a clean detached scratch checkout.
        let base_passed = {
            let scratch =
                ScratchWorktreeGuard::checkout(repo, tree_oid, quarantine_dir.as_deref())?;
            match verifier(scratch.path(), solution_id) {
                Ok(()) => {
                    cells.push(TestTransferCell {
                        solution_id: solution_id.clone(),
                        test_suite_id: "base".to_string(),
                        passed: true,
                        detail: None,
                    });
                    true
                }
                Err(reason) => {
                    cells.push(TestTransferCell {
                        solution_id: solution_id.clone(),
                        test_suite_id: "base".to_string(),
                        passed: false,
                        detail: Some(reason),
                    });
                    false
                }
            }
        };
        pass_signature.push(base_passed);

        // 2. Run each peer candidate's extracted test hunks in a fresh detached scratch checkout.
        let mut peer_passed = 0usize;
        for (suite_id, test_atoms) in &peer_suites {
            let scratch =
                ScratchWorktreeGuard::checkout(repo, tree_oid, quarantine_dir.as_deref())?;
            let (passed, detail) = match scratch.apply_test_overlay(test_atoms) {
                Ok(()) => match verifier(scratch.path(), &format!("{solution_id}+{suite_id}")) {
                    Ok(()) => (true, None),
                    Err(reason) => (false, Some(reason)),
                },
                Err(err) => (false, Some(format!("test overlay conflict: {err}"))),
            };
            if passed {
                peer_passed += 1;
            }
            pass_signature.push(passed);
            cells.push(TestTransferCell {
                solution_id: solution_id.clone(),
                test_suite_id: suite_id.clone(),
                passed,
                detail,
            });
        }

        raw_rows.push(RawVerificationRow {
            solution_id: solution_id.clone(),
            tree_oid: tree_oid.clone(),
            base_passed,
            peer_passed,
            peer_total: peer_suites.len(),
            pass_signature,
            cells,
        });
    }

    // Compute CodeT dual execution agreement cluster sizes by identical pass signature.
    let mut cluster_counts: BTreeMap<Vec<bool>, usize> = BTreeMap::new();
    for row in &raw_rows {
        *cluster_counts
            .entry(row.pass_signature.clone())
            .or_insert(0) += 1;
    }

    let mut rows: Vec<DualExecutionRow> = raw_rows
        .into_iter()
        .map(|raw| {
            let cluster_size = cluster_counts
                .get(&raw.pass_signature)
                .copied()
                .unwrap_or(1);
            let total_passed = raw.pass_signature.iter().filter(|&&p| p).count();
            // CodeT dual execution agreement score: cluster_size * passed_tests.
            // Candidates failing the base suite are penalized to 0.0 so invalid
            // merges are filtered out.
            let dual_agreement_score = if raw.base_passed {
                (cluster_size * total_passed) as f64
            } else {
                0.0
            };
            DualExecutionRow {
                solution_id: raw.solution_id,
                tree_oid: raw.tree_oid,
                base_passed: raw.base_passed,
                peer_tests_passed: raw.peer_passed,
                peer_tests_total: raw.peer_total,
                cluster_size,
                dual_agreement_score,
                cells: raw.cells,
            }
        })
        .collect();

    // Rank rows deterministically: base_passed desc, dual_agreement_score desc,
    // peer_tests_passed desc, solution_id asc.
    rows.sort_by(|a, b| {
        b.base_passed
            .cmp(&a.base_passed)
            .then_with(|| b.dual_agreement_score.total_cmp(&a.dual_agreement_score))
            .then_with(|| b.peer_tests_passed.cmp(&a.peer_tests_passed))
            .then_with(|| a.solution_id.cmp(&b.solution_id))
    });

    let top_ranked_solution_id = rows
        .first()
        .filter(|r| r.base_passed)
        .map(|r| r.solution_id.clone());

    Ok(DualExecutionMatrix {
        test_suite_ids,
        rows,
        top_ranked_solution_id,
    })
}

fn atoms_already_present(existing: Option<&str>, atoms: &[EditAtom]) -> bool {
    let Some(text) = existing else {
        return atoms.iter().all(|a| a.is_deleted_file);
    };
    let lines: Vec<&str> = text.lines().collect();
    atoms.iter().all(|atom| {
        if atom.is_deleted_file {
            return false;
        }
        if atom.added_lines.is_empty() {
            return true;
        }
        let target: Vec<&str> = atom.added_lines.iter().map(String::as_str).collect();
        lines.windows(target.len()).any(|w| w == target.as_slice())
    })
}

fn safe_join_scratch(base: &Path, rel_path: &str) -> Result<PathBuf, FusionError> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err(FusionError::Verification(
            "empty or invalid relative path in test overlay".to_string(),
        ));
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(FusionError::Verification(format!(
            "refusing unsafe test overlay path: {rel_path}"
        )));
    }
    Ok(base.join(rel))
}
