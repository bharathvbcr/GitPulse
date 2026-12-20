// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic edit-atom consensus and Evidence-Constrained Fusion (ECF).
//!
//! Inspired by PatchFusion (`arXiv:2607.01597`), this module decomposes
//! Best-of-N candidates into canonical [`EditAtom`]s, groups identical edits
//! across candidates, detects overlapping base-span conflicts per file, and
//! resolves conflicts deterministically using verification evidence, consensus
//! support, and [`crate::engine::best_of_n::score_candidate`] tie-breaking.
//!
//! All internal collections use `BTreeMap` / `BTreeSet` so fusion decisions are
//! bit-for-bit deterministic across runs and platforms.

use crate::engine::best_of_n::score_candidate;
use crate::engine::research_patch_fusion::atoms::{CandidatePatch, EditAtom, EditAtomKey};
use crate::engine::research_patch_fusion::{require_runtime_flag, FusionError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// External verification evidence for a single candidate (from CI, CodeT cross-
/// verification, or S* distinguishing tests).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CandidateEvidence {
    /// Whether the candidate passed its own base test suite (if executed).
    pub base_tests_passed: Option<bool>,
    /// Dual execution agreement score from CodeT cross-candidate verification.
    pub cross_verify_score: f64,
    /// Number of peer candidate tests passed by this candidate.
    pub peer_tests_passed: usize,
    /// Number of S* distinguishing tests passed by this candidate.
    pub distinguishing_passed: usize,
}

impl CandidateEvidence {
    /// Converts verification evidence into a non-negative deterministic weight
    /// used by Evidence-Constrained Fusion to prioritize verified atoms over
    /// unverified or failing ones.
    pub fn weight(&self) -> f64 {
        let base = match self.base_tests_passed {
            Some(true) => 10.0,
            None => 2.0,
            Some(false) => 0.25,
        };
        base + self.cross_verify_score.max(0.0)
            + (self.peer_tests_passed as f64 * 1.5)
            + (self.distinguishing_passed as f64 * 3.0)
    }
}

/// Tuning knobs for deterministic edit-atom consensus and ECF conflict pruning.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionConfig {
    /// Minimum number of supporting candidates required for a non-conflicting
    /// atom to be included (`1` allows complementary single-candidate hunks).
    pub min_support: usize,
    /// When true, prune atoms that originate exclusively from candidates whose
    /// CI or base tests explicitly failed whenever at least one verified/viable
    /// candidate exists.
    pub prune_failed_only_atoms: bool,
    /// When true, if an unresolvable conflict cluster has an exact tie in
    /// evidence and support with zero verified backing, fall back to the
    /// highest-ranked verified single candidate instead of guessing.
    pub fallback_on_unverified_tie: bool,
}

impl Default for FusionConfig {
    fn default() -> Self {
        Self {
            min_support: 1,
            prune_failed_only_atoms: true,
            fallback_on_unverified_tie: true,
        }
    }
}

/// Record of how one overlapping conflict cluster was resolved by ECF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictResolution {
    pub path: String,
    pub base_start: usize,
    pub base_len: usize,
    pub chosen_hash: String,
    pub chosen_support: usize,
    pub pruned_hashes: Vec<String>,
    pub reason: String,
}

/// High-level outcome of deterministic edit-atom fusion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FusionOutcome {
    /// Complementary or consensus atoms were combined into a fused edit plan.
    Fused,
    /// Unresolvable conflict or lack of complementary atoms triggered
    /// deterministic fallback to the highest-ranked single candidate.
    FallbackToSingle {
        winner_candidate_id: String,
        reason: String,
    },
}

/// Complete deterministic fusion decision produced by [`fuse_candidates`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionPlan {
    pub base_oid: String,
    pub outcome: FusionOutcome,
    /// Selected non-overlapping edit atoms grouped deterministically by path.
    pub selected_atoms: Vec<EditAtom>,
    /// Conflict clusters detected and resolved (or pruned) during ECF.
    pub conflicts: Vec<ConflictResolution>,
    /// Paths that had at least one overlapping edit conflict.
    pub conflict_paths: Vec<String>,
    /// Number of unique candidate atoms considered before pruning.
    pub total_unique_atoms: usize,
    /// Number of atoms pruned by ECF conflict resolution or failure filtering.
    pub pruned_atoms: usize,
    /// Baseline single-winner candidate ID according to `score_candidate`.
    pub baseline_winner_id: String,
    /// Baseline single-winner composite score according to `score_candidate`.
    pub baseline_winner_score: f64,
    /// Participating candidate IDs sorted deterministically.
    pub candidate_ids: Vec<String>,
}

/// Summary struct pairing a [`FusionPlan`] with structured consensus metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsensusDecision {
    pub plan: FusionPlan,
    pub selected_by_path: BTreeMap<String, Vec<EditAtom>>,
}

#[derive(Debug, Clone)]
struct AtomSupport {
    atom: EditAtom,
    supporters: BTreeSet<String>,
    evidence_weight: f64,
    max_candidate_score: f64,
    any_verified: bool,
    all_failed: bool,
}

/// Executes deterministic edit-atom consensus and Evidence-Constrained Fusion
/// across a set of [`CandidatePatch`]es sharing one `base_oid`.
///
/// Refuses to run unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is set in the
/// environment.
pub fn fuse_candidates(
    candidates: &[CandidatePatch],
    evidence: &BTreeMap<String, CandidateEvidence>,
    config: &FusionConfig,
) -> Result<ConsensusDecision, FusionError> {
    require_runtime_flag()?;
    fuse_candidates_unchecked(candidates, evidence, config)
}

/// Internal deterministic fusion core invoked after the runtime guard has been
/// verified. Kept `pub(crate)` so unit tests can exercise consensus logic
/// without mutating process-global environment variables.
pub(crate) fn fuse_candidates_unchecked(
    candidates: &[CandidatePatch],
    evidence: &BTreeMap<String, CandidateEvidence>,
    config: &FusionConfig,
) -> Result<ConsensusDecision, FusionError> {
    if candidates.is_empty() {
        return Err(FusionError::InvalidCandidateSet(
            "at least one candidate is required for fusion".to_string(),
        ));
    }

    let base_oid = candidates[0].base_oid.clone();
    for cand in candidates.iter().skip(1) {
        if cand.base_oid != base_oid {
            return Err(FusionError::InvalidCandidateSet(format!(
                "candidate {} has base_oid {} which differs from {}",
                cand.candidate_id, cand.base_oid, base_oid
            )));
        }
    }

    // Score every candidate using the production `score_candidate` baseline for
    // apples-to-apples comparison and deterministic tie-breaking.
    let mut candidate_scores: BTreeMap<String, f64> = BTreeMap::new();
    let mut candidate_failed: BTreeMap<String, bool> = BTreeMap::new();
    let mut candidate_verified: BTreeMap<String, bool> = BTreeMap::new();
    let mut candidate_weights: BTreeMap<String, f64> = BTreeMap::new();

    for cand in candidates {
        let scored = score_candidate(&cand.metrics);
        candidate_scores.insert(cand.candidate_id.clone(), scored.composite_score);

        let ev = evidence
            .get(&cand.candidate_id)
            .cloned()
            .unwrap_or_else(|| {
                let base_tests_passed = cand.metrics.ci.as_ref().map(|ci| ci.all_passed);
                CandidateEvidence {
                    base_tests_passed,
                    ..CandidateEvidence::default()
                }
            });
        let failed = ev.base_tests_passed == Some(false)
            || cand.metrics.ci.as_ref().is_some_and(|ci| !ci.all_passed);
        let verified = ev.base_tests_passed == Some(true)
            || cand.metrics.ci.as_ref().is_some_and(|ci| ci.all_passed);

        candidate_failed.insert(cand.candidate_id.clone(), failed);
        candidate_verified.insert(cand.candidate_id.clone(), verified);
        candidate_weights.insert(cand.candidate_id.clone(), ev.weight());
    }

    let any_viable_candidate = candidate_failed.values().any(|&failed| !failed);

    // Baseline single-winner: highest `score_candidate` composite_score,
    // breaking ties deterministically by lexicographical `candidate_id`.
    let mut ranked_candidates: Vec<&CandidatePatch> = candidates.iter().collect();
    ranked_candidates.sort_by(|a, b| {
        let sa = candidate_scores
            .get(&a.candidate_id)
            .copied()
            .unwrap_or(f64::NEG_INFINITY);
        let sb = candidate_scores
            .get(&b.candidate_id)
            .copied()
            .unwrap_or(f64::NEG_INFINITY);
        sb.total_cmp(&sa)
            .then_with(|| a.candidate_id.cmp(&b.candidate_id))
    });
    let baseline_winner = ranked_candidates[0];
    let baseline_winner_id = baseline_winner.candidate_id.clone();
    let baseline_winner_score = candidate_scores
        .get(&baseline_winner_id)
        .copied()
        .unwrap_or(0.0);

    // Deduplicate and tally cross-candidate support for every canonical EditAtom.
    let mut by_key: BTreeMap<EditAtomKey, AtomSupport> = BTreeMap::new();
    for cand in candidates {
        let cand_score = candidate_scores
            .get(&cand.candidate_id)
            .copied()
            .unwrap_or(0.0);
        let cand_weight = candidate_weights
            .get(&cand.candidate_id)
            .copied()
            .unwrap_or(1.0);
        let cand_failed = candidate_failed
            .get(&cand.candidate_id)
            .copied()
            .unwrap_or(false);
        let cand_verified = candidate_verified
            .get(&cand.candidate_id)
            .copied()
            .unwrap_or(false);

        for atom in &cand.atoms {
            let key = atom.key();
            let entry = by_key.entry(key).or_insert_with(|| AtomSupport {
                atom: atom.clone(),
                supporters: BTreeSet::new(),
                evidence_weight: 0.0,
                max_candidate_score: cand_score,
                any_verified: false,
                all_failed: true,
            });
            if entry.supporters.insert(cand.candidate_id.clone()) {
                entry.evidence_weight += cand_weight;
                if cand_score > entry.max_candidate_score {
                    entry.max_candidate_score = cand_score;
                }
                entry.any_verified |= cand_verified;
                entry.all_failed &= cand_failed;
            }
        }
    }

    let total_unique_atoms = by_key.len();

    // Group unique atoms by file path for per-file span conflict detection.
    let mut by_path: BTreeMap<String, Vec<AtomSupport>> = BTreeMap::new();
    let mut pruned_atoms = 0usize;

    for support in by_key.into_values() {
        if support.supporters.len() < config.min_support {
            pruned_atoms += 1;
            continue;
        }
        if config.prune_failed_only_atoms && any_viable_candidate && support.all_failed {
            pruned_atoms += 1;
            continue;
        }
        by_path
            .entry(support.atom.path.clone())
            .or_default()
            .push(support);
    }

    let mut selected_by_path: BTreeMap<String, Vec<EditAtom>> = BTreeMap::new();
    let mut conflicts: Vec<ConflictResolution> = Vec::new();
    let mut conflict_paths_set: BTreeSet<String> = BTreeSet::new();
    let mut unresolvable_tie_paths: Vec<String> = Vec::new();

    for (path, mut file_atoms) in by_path {
        // Sort atoms deterministically by base span, then payload_hash.
        file_atoms.sort_by(|a, b| {
            a.atom
                .base_start
                .cmp(&b.atom.base_start)
                .then_with(|| a.atom.base_len.cmp(&b.atom.base_len))
                .then_with(|| a.atom.payload_hash.cmp(&b.atom.payload_hash))
        });

        // Partition into connected components of conflicting atoms.
        let clusters = build_conflict_clusters(file_atoms);
        let mut chosen_for_file: Vec<EditAtom> = Vec::new();

        for mut cluster in clusters {
            if cluster.len() == 1 {
                chosen_for_file.push(cluster.remove(0).atom);
                continue;
            }

            conflict_paths_set.insert(path.clone());

            // Rank conflicting variants by Evidence-Constrained Fusion priority:
            // 1. Total verification-backed evidence weight (descending)
            // 2. Cross-candidate support count (descending)
            // 3. Max individual `score_candidate` composite score (descending)
            // 4. Lexicographical `payload_hash` (ascending, deterministic tie-break)
            cluster.sort_by(|a, b| {
                b.evidence_weight
                    .total_cmp(&a.evidence_weight)
                    .then_with(|| b.supporters.len().cmp(&a.supporters.len()))
                    .then_with(|| b.max_candidate_score.total_cmp(&a.max_candidate_score))
                    .then_with(|| a.atom.payload_hash.cmp(&b.atom.payload_hash))
            });

            let best = &cluster[0];
            let second = &cluster[1];
            let exact_unverified_tie = !best.any_verified
                && !second.any_verified
                && (best.evidence_weight - second.evidence_weight).abs() < 1e-9
                && best.supporters.len() == second.supporters.len()
                && (best.max_candidate_score - second.max_candidate_score).abs() < 1e-9;

            if exact_unverified_tie && config.fallback_on_unverified_tie {
                unresolvable_tie_paths.push(path.clone());
                pruned_atoms += cluster.len();
                conflicts.push(ConflictResolution {
                    path: path.clone(),
                    base_start: best.atom.base_start,
                    base_len: best.atom.base_len,
                    chosen_hash: String::new(),
                    chosen_support: 0,
                    pruned_hashes: cluster
                        .iter()
                        .map(|c| c.atom.payload_hash.clone())
                        .collect(),
                    reason: "unverified exact tie in conflicting hunk; deferred to fallback"
                        .to_string(),
                });
                continue;
            }

            let winner = cluster.remove(0);
            let pruned_hashes: Vec<String> = cluster
                .iter()
                .map(|c| c.atom.payload_hash.clone())
                .collect();
            pruned_atoms += pruned_hashes.len();

            conflicts.push(ConflictResolution {
                path: path.clone(),
                base_start: winner.atom.base_start,
                base_len: winner.atom.base_len,
                chosen_hash: winner.atom.payload_hash.clone(),
                chosen_support: winner.supporters.len(),
                pruned_hashes,
                reason: format!(
                    "ECF selected atom with evidence_weight={:.2}, support={}, max_score={:.3}",
                    winner.evidence_weight,
                    winner.supporters.len(),
                    winner.max_candidate_score
                ),
            });

            chosen_for_file.push(winner.atom);
        }

        chosen_for_file.sort_by(|a, b| {
            a.base_start
                .cmp(&b.base_start)
                .then_with(|| a.base_len.cmp(&b.base_len))
                .then_with(|| a.payload_hash.cmp(&b.payload_hash))
        });

        if !chosen_for_file.is_empty() {
            selected_by_path.insert(path, chosen_for_file);
        }
    }

    let candidate_ids: Vec<String> = candidates
        .iter()
        .map(|c| c.candidate_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let conflict_paths: Vec<String> = conflict_paths_set.into_iter().collect();

    // If any conflict cluster hit an unresolvable unverified tie, fall back
    // deterministically to the highest-ranked single candidate.
    if !unresolvable_tie_paths.is_empty() {
        let mut fallback_by_path: BTreeMap<String, Vec<EditAtom>> = BTreeMap::new();
        for atom in &baseline_winner.atoms {
            fallback_by_path
                .entry(atom.path.clone())
                .or_default()
                .push(atom.clone());
        }
        let selected_atoms: Vec<EditAtom> = fallback_by_path
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        let reason = format!(
            "unresolvable unverified conflict tie on path(s): {}",
            unresolvable_tie_paths.join(", ")
        );
        let plan = FusionPlan {
            base_oid,
            outcome: FusionOutcome::FallbackToSingle {
                winner_candidate_id: baseline_winner_id.clone(),
                reason,
            },
            selected_atoms,
            conflicts,
            conflict_paths,
            total_unique_atoms,
            pruned_atoms,
            baseline_winner_id,
            baseline_winner_score,
            candidate_ids,
        };
        return Ok(ConsensusDecision {
            plan,
            selected_by_path: fallback_by_path,
        });
    }

    let selected_atoms: Vec<EditAtom> = selected_by_path
        .values()
        .flat_map(|v| v.iter().cloned())
        .collect();

    let plan = FusionPlan {
        base_oid,
        outcome: FusionOutcome::Fused,
        selected_atoms,
        conflicts,
        conflict_paths,
        total_unique_atoms,
        pruned_atoms,
        baseline_winner_id,
        baseline_winner_score,
        candidate_ids,
    };

    Ok(ConsensusDecision {
        plan,
        selected_by_path,
    })
}

/// Groups atoms within a single file into connected components where any two
/// atoms with overlapping base-line spans share a cluster.
fn build_conflict_clusters(atoms: Vec<AtomSupport>) -> Vec<Vec<AtomSupport>> {
    let n = atoms.len();
    if n <= 1 {
        return if n == 0 { Vec::new() } else { vec![atoms] };
    }

    let mut visited = vec![false; n];
    let mut clusters: Vec<Vec<AtomSupport>> = Vec::new();

    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut stack = vec![start];
        visited[start] = true;
        let mut indices = Vec::new();

        while let Some(cur) = stack.pop() {
            indices.push(cur);
            for next in 0..n {
                if !visited[next] && atoms[cur].atom.conflicts_with(&atoms[next].atom) {
                    visited[next] = true;
                    stack.push(next);
                }
            }
        }
        indices.sort_unstable();
        clusters.push(indices.into_iter().map(|i| atoms[i].clone()).collect());
    }

    clusters
}
