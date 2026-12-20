// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic local-metric complexity scoring and adaptive fan-out
//! recommendations for `BestOfNCoordinator` and `agent_bus`.
//!
//! Uses zero paid LLM or external API calls; relies exclusively on local
//! repository metrics (candidate file count, distinct modules, DevMap CSR
//! blast-radius size, recent churn, and prompt length).

use super::{require_runtime_flag, TaskRoutingError};
use crate::engine::agent_bus::MAX_FANOUT_TARGETS;
use crate::engine::best_of_n::{MAX_RACE_CANDIDATES, MIN_RACE_CANDIDATES};
use devmap_store::IncrementalDigestEngine;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

/// Local repository complexity signals used for deterministic routing & fan-out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoComplexityMetrics {
    pub touched_files_count: usize,
    pub predicted_blast_nodes: usize,
    pub cross_module_count: usize,
    pub recent_churn_commits: usize,
    pub prompt_chars: usize,
}

/// Coarse complexity tier derived deterministically from [`RepoComplexityMetrics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplexityTier {
    Low,
    Medium,
    High,
    Critical,
}

/// Deterministic fan-out recommendation for `BestOfNCoordinator::create_race`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceFanoutRecommendation {
    pub complexity_score: u32,
    pub tier: ComplexityTier,
    /// Recommended candidate count clamped to `MIN_RACE_CANDIDATES..=MAX_RACE_CANDIDATES`.
    pub recommended_n: usize,
    /// Deterministic subset of candidate labels selected for launch.
    pub selected_labels: Vec<String>,
    pub rationale: String,
}

/// Deterministic fan-out cap and routing strategy for `agent_bus` provider broadcasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusFanoutRecommendation {
    pub complexity_score: u32,
    pub tier: ComplexityTier,
    /// Recommended live-peer target cap (`1..=MAX_FANOUT_TARGETS`).
    pub max_targets: usize,
    /// `"single_specialist"`, `"paired_review"`, or `"cohort_broadcast"`.
    pub routing_strategy: String,
    pub rationale: String,
}

/// Computes a deterministic 0..=100 complexity score and tier from local metrics.
pub fn score_complexity(metrics: &RepoComplexityMetrics) -> (u32, ComplexityTier) {
    let file_pts = (metrics.touched_files_count.min(12) as u32) * 3; // up to 36
    let blast_pts = metrics.predicted_blast_nodes.min(30) as u32; // up to 30
    let module_pts = (metrics.cross_module_count.min(6) as u32) * 4; // up to 24
    let churn_pts = (metrics.recent_churn_commits.min(10) as u32) / 2; // up to 5
    let prompt_pts = ((metrics.prompt_chars / 500).min(5)) as u32; // up to 5
    let score = (file_pts + blast_pts + module_pts + churn_pts + prompt_pts).min(100);
    let tier = match score {
        0..=24 => ComplexityTier::Low,
        25..=54 => ComplexityTier::Medium,
        55..=79 => ComplexityTier::High,
        _ => ComplexityTier::Critical,
    };
    (score, tier)
}

/// Recommends an adaptive candidate count `N` (`2..=8`) and deterministic subset
/// of candidate labels for `BestOfNCoordinator`.
pub fn recommend_best_of_n_fanout(
    metrics: &RepoComplexityMetrics,
    candidate_labels: &[String],
) -> Result<RaceFanoutRecommendation, TaskRoutingError> {
    require_runtime_flag()?;
    let (score, tier) = score_complexity(metrics);
    let target_n = match tier {
        ComplexityTier::Low => 2,
        ComplexityTier::Medium => 3,
        ComplexityTier::High => 5,
        ComplexityTier::Critical => MAX_RACE_CANDIDATES,
    };
    let available = candidate_labels.len();
    let recommended_n = if available == 0 {
        0
    } else {
        target_n
            .clamp(MIN_RACE_CANDIDATES, MAX_RACE_CANDIDATES)
            .min(available)
    };
    let selected_labels: Vec<String> = candidate_labels
        .iter()
        .take(recommended_n)
        .cloned()
        .collect();
    let rationale = format!(
        "tier={tier:?} score={score}/100 (files={}, blast_nodes={}, modules={}) -> N={recommended_n}",
        metrics.touched_files_count, metrics.predicted_blast_nodes, metrics.cross_module_count
    );
    Ok(RaceFanoutRecommendation {
        complexity_score: score,
        tier,
        recommended_n,
        selected_labels,
        rationale,
    })
}

/// Recommends a deterministic fan-out target cap (`1..=MAX_FANOUT_TARGETS`) and
/// routing strategy for `agent_bus` provider-class fan-out.
pub fn recommend_agent_bus_fanout(
    metrics: &RepoComplexityMetrics,
    live_peer_count: usize,
) -> Result<BusFanoutRecommendation, TaskRoutingError> {
    require_runtime_flag()?;
    let (score, tier) = score_complexity(metrics);
    let (cap, strategy) = match tier {
        ComplexityTier::Low => (1usize, "single_specialist"),
        ComplexityTier::Medium => (2usize, "paired_review"),
        ComplexityTier::High => (4usize, "cohort_broadcast"),
        ComplexityTier::Critical => (8usize.min(MAX_FANOUT_TARGETS), "cohort_broadcast"),
    };
    let max_targets = if live_peer_count == 0 {
        0
    } else {
        cap.min(live_peer_count).clamp(1, MAX_FANOUT_TARGETS)
    };
    let rationale = format!(
        "tier={tier:?} score={score}/100 (files={}, blast_nodes={}, modules={}) -> strategy={strategy} cap={max_targets}",
        metrics.touched_files_count, metrics.predicted_blast_nodes, metrics.cross_module_count
    );
    Ok(BusFanoutRecommendation {
        complexity_score: score,
        tier,
        max_targets,
        routing_strategy: strategy.to_string(),
        rationale,
    })
}

/// Collects local repository complexity metrics without external network or LLM calls.
pub fn collect_local_repo_metrics(
    _repo: &Path,
    candidate_files: &[String],
    prompt: &str,
    csr_opt: Option<&devmap_store::CsrGraphReader>,
    store_opt: Option<&devmap_store::Store>,
) -> RepoComplexityMetrics {
    let mut normalized_files = BTreeSet::new();
    let mut modules = BTreeSet::new();
    for f in candidate_files {
        let clean = f.trim().trim_start_matches("./").replace('\\', "/");
        if clean.is_empty() {
            continue;
        }
        normalized_files.insert(clean.clone());
        let module = clean
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_else(|| ".".to_string());
        modules.insert(module);
    }

    let mut blast_nodes = BTreeSet::new();
    if let Some(csr) = csr_opt {
        let mut queue = VecDeque::new();
        for path in &normalized_files {
            let f_hash = IncrementalDigestEngine::hash_bytes(path.as_bytes());
            for nid in csr.nodes_by_file_path_hash(f_hash) {
                if blast_nodes.insert(nid) {
                    queue.push_back((nid, 0usize));
                }
            }
            if let Some(store) = store_opt {
                if let Ok(Some(page)) = store.latest_symbols_for_file(path) {
                    for row in page.rows {
                        for name in [row.qualified_name.as_str(), row.name.as_str()] {
                            let s_hash = IncrementalDigestEngine::hash_bytes(name.as_bytes());
                            for nid in csr.nodes_by_name_hash(s_hash) {
                                if blast_nodes.insert(nid) {
                                    queue.push_back((nid, 0usize));
                                }
                            }
                        }
                    }
                }
            }
        }
        while let Some((u, depth)) = queue.pop_front() {
            if depth >= 2 || blast_nodes.len() >= 256 {
                break;
            }
            for &v in csr.outgoing_edges(u) {
                if v != u && blast_nodes.insert(v) && depth + 1 < 2 {
                    queue.push_back((v, depth + 1));
                }
            }
        }
    }

    RepoComplexityMetrics {
        touched_files_count: normalized_files.len(),
        predicted_blast_nodes: blast_nodes.len(),
        cross_module_count: modules.len(),
        recent_churn_commits: 0,
        prompt_chars: prompt.chars().count(),
    }
}
