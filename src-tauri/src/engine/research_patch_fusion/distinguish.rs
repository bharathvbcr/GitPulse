// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Optional pairwise distinguishing-test comparison inspired by S*
//! (`arXiv:2502.14382`).
//!
//! When two or more candidates (or a single winner and a fused tree) both pass
//! the base test suite, scalar scoring alone cannot tell which behavioral
//! variant is superior. This module runs targeted distinguishing tests in
//! detached [`ScratchWorktreeGuard`] checkouts to separate passing candidates
//! deterministically.

use crate::engine::research_patch_fusion::atoms::EditAtom;
use crate::engine::research_patch_fusion::cross_verify::{
    CrossCandidateVerifier, ScratchWorktreeGuard, TrustPolicy,
};
use crate::engine::research_patch_fusion::{require_runtime_flag, FusionError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One distinguishing test case designed to discriminate between two passing
/// candidate patches (e.g., an edge-case assertion or behavioral probe).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistinguishingTest {
    pub id: String,
    pub description: String,
    /// Optional test file edits overlaid onto each candidate's scratch worktree.
    pub test_atoms: Vec<EditAtom>,
}

/// Outcome of running one [`DistinguishingTest`] against one passing candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistinguishingVerdict {
    pub test_id: String,
    pub candidate_id: String,
    pub passed: bool,
    pub detail: Option<String>,
}

/// Result of pairwise distinguishing-test discrimination across passing candidates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistinguishingComparison {
    pub candidates_compared: Vec<String>,
    pub tests_run: usize,
    pub per_candidate_passed: BTreeMap<String, usize>,
    pub verdicts: Vec<DistinguishingVerdict>,
    pub winner_id: Option<String>,
    pub tie_broken: bool,
}

/// Runs optional S*-inspired distinguishing tests when `>= 2` passing
/// candidates need behavioral discrimination.
///
/// Enforces both `WAYLODE_RESEARCH_PATCH_FUSION=1` and explicit [`TrustPolicy`].
pub fn run_distinguishing_comparison(
    repo: &Path,
    trust: TrustPolicy,
    passing_candidates: &[(String, String, Option<PathBuf>)],
    tests: &[DistinguishingTest],
    verifier: &mut CrossCandidateVerifier<'_>,
) -> Result<DistinguishingComparison, FusionError> {
    require_runtime_flag()?;
    run_distinguishing_comparison_unchecked(repo, trust, passing_candidates, tests, verifier)
}

pub(crate) fn run_distinguishing_comparison_unchecked(
    repo: &Path,
    trust: TrustPolicy,
    passing_candidates: &[(String, String, Option<PathBuf>)],
    tests: &[DistinguishingTest],
    verifier: &mut CrossCandidateVerifier<'_>,
) -> Result<DistinguishingComparison, FusionError> {
    trust.require_trusted(repo)?;

    let candidates_compared: Vec<String> = passing_candidates
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect();
    let mut per_candidate_passed: BTreeMap<String, usize> = candidates_compared
        .iter()
        .map(|id| (id.clone(), 0usize))
        .collect();

    if passing_candidates.len() < 2 || tests.is_empty() {
        return Ok(DistinguishingComparison {
            candidates_compared,
            tests_run: 0,
            per_candidate_passed,
            verdicts: Vec::new(),
            winner_id: passing_candidates.first().map(|(id, _, _)| id.clone()),
            tie_broken: false,
        });
    }

    let mut verdicts = Vec::with_capacity(passing_candidates.len() * tests.len());

    for test in tests {
        for (candidate_id, tree_oid, quarantine_dir) in passing_candidates {
            let scratch =
                ScratchWorktreeGuard::checkout(repo, tree_oid, quarantine_dir.as_deref())?;
            let (passed, detail) = if test.test_atoms.is_empty() {
                match verifier(scratch.path(), &format!("{candidate_id}::{}", test.id)) {
                    Ok(()) => (true, None),
                    Err(reason) => (false, Some(reason)),
                }
            } else {
                match scratch.apply_test_overlay(&test.test_atoms) {
                    Ok(()) => {
                        match verifier(scratch.path(), &format!("{candidate_id}::{}", test.id)) {
                            Ok(()) => (true, None),
                            Err(reason) => (false, Some(reason)),
                        }
                    }
                    Err(err) => (false, Some(format!("overlay conflict: {err}"))),
                }
            };

            if passed {
                if let Some(count) = per_candidate_passed.get_mut(candidate_id) {
                    *count += 1;
                }
            }
            verdicts.push(DistinguishingVerdict {
                test_id: test.id.clone(),
                candidate_id: candidate_id.clone(),
                passed,
                detail,
            });
        }
    }

    let mut ranked: Vec<(String, usize)> = per_candidate_passed
        .iter()
        .map(|(id, &count)| (id.clone(), count))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let tie_broken = ranked.len() >= 2 && ranked[0].1 > ranked[1].1;
    let winner_id = ranked.first().map(|(id, _)| id.clone());

    Ok(DistinguishingComparison {
        candidates_compared,
        tests_run: tests.len(),
        per_candidate_passed,
        verdicts,
        winner_id,
        tie_broken,
    })
}
