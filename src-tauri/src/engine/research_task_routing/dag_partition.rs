// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Blast-radius-aware cohort partitioning for `CampaignDagSupervisor`.
//!
//! Predicts each pending node's write footprint from its declared `lease_scopes`
//! plus optional bounded DevMap CSR blast-radius expansion so disjoint `Author`
//! cohorts launch first and conflicting `Author` nodes serialize cleanly.

use super::{require_runtime_flag, TaskRoutingError};
use crate::campaigns::dag::{CampaignDag, CampaignNode, NodeRole, NodeStatus};
use devmap_store::IncrementalDigestEngine;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Configuration for Study 010 blast-radius DAG scheduling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlastRadiusRoutingConfig {
    /// Maximum directed CSR hops when expanding a node's predicted blast radius.
    pub max_hops: usize,
    /// Cap on visited CSR nodes per DAG node to bound scheduling latency.
    pub max_visited_per_node: usize,
    /// When true, prioritize nodes with smaller predicted blast radius first
    /// (deterministic tie-break by node ID) to maximize concurrent cohort packing.
    pub prefer_smallest_blast_first: bool,
}

impl Default for BlastRadiusRoutingConfig {
    fn default() -> Self {
        Self {
            max_hops: 2,
            max_visited_per_node: 512,
            prefer_smallest_blast_first: true,
        }
    }
}

/// Predicted write & semantic blast-radius footprint for one `CampaignNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PredictedNodeFootprint {
    pub node_id: String,
    pub role: NodeRole,
    pub scope_paths: BTreeSet<String>,
    pub dir_prefixes: BTreeSet<String>,
    pub csr_nodes: BTreeSet<u32>,
    pub blast_weight: usize,
}

/// Record of a ready node deferred because its predicted blast radius overlapped
/// a currently running or higher-priority selected node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredConflict {
    pub node_id: String,
    pub conflicts_with: Vec<String>,
    pub overlapping_scopes: Vec<String>,
    pub overlapping_csr_nodes: usize,
}

/// Deterministic blast-radius schedule output for `CampaignDagSupervisor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlastRadiusSchedulePlan {
    /// Disjoint cohort selected to launch immediately (bounded by available slots).
    pub selected_cohort: Vec<String>,
    /// Ready nodes deferred to avoid concurrent blast-radius collisions.
    pub deferred_conflicts: Vec<DeferredConflict>,
    /// Predicted footprints for all running and ready nodes.
    pub predicted_footprints: BTreeMap<String, PredictedNodeFootprint>,
    /// Full deterministic partition of all ready nodes into conflict-free waves.
    pub serialized_cohorts: Vec<Vec<String>>,
}

fn normalize_scope(raw: &str) -> String {
    raw.trim().trim_start_matches("./").replace('\\', "/")
}

/// Computes the deterministic predicted blast-radius footprint for `node`.
pub fn predict_node_footprint(
    node: &CampaignNode,
    csr_opt: Option<&devmap_store::CsrGraphReader>,
    store_opt: Option<&devmap_store::Store>,
    config: &BlastRadiusRoutingConfig,
) -> PredictedNodeFootprint {
    let mut scope_paths = BTreeSet::new();
    let mut dir_prefixes = BTreeSet::new();
    for raw in &node.lease_scopes {
        let norm = normalize_scope(raw);
        if norm.is_empty() {
            continue;
        }
        if norm.ends_with('/') {
            dir_prefixes.insert(norm);
        } else {
            scope_paths.insert(norm);
        }
    }

    let mut csr_nodes = BTreeSet::new();
    if let Some(csr) = csr_opt {
        let mut seed_nodes = BTreeSet::new();
        // Match file path hashes directly in CSR.
        for path in &scope_paths {
            let f_hash = IncrementalDigestEngine::hash_bytes(path.as_bytes());
            for nid in csr.nodes_by_file_path_hash(f_hash) {
                seed_nodes.insert(nid);
            }
            if let Some(store) = store_opt {
                if let Ok(Some(page)) = store.latest_symbols_for_file(path) {
                    for row in page.rows {
                        for name in [row.qualified_name.as_str(), row.name.as_str()] {
                            let s_hash = IncrementalDigestEngine::hash_bytes(name.as_bytes());
                            for nid in csr.nodes_by_name_hash(s_hash) {
                                seed_nodes.insert(nid);
                            }
                        }
                    }
                }
            }
        }

        // Bounded k-hop BFS expansion from seed nodes.
        let max_hops = config.max_hops.min(4);
        let max_visited = config.max_visited_per_node.max(16);
        let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
        for &s in &seed_nodes {
            if csr_nodes.insert(s) {
                queue.push_back((s, 0));
            }
        }
        while let Some((u, depth)) = queue.pop_front() {
            if depth >= max_hops || csr_nodes.len() >= max_visited {
                break;
            }
            for &v in csr.outgoing_edges(u) {
                if v != u && csr_nodes.insert(v) {
                    if csr_nodes.len() >= max_visited {
                        break;
                    }
                    if depth + 1 < max_hops {
                        queue.push_back((v, depth + 1));
                    }
                }
            }
        }
    }

    let blast_weight = scope_paths.len() + dir_prefixes.len() * 4 + csr_nodes.len();
    PredictedNodeFootprint {
        node_id: node.id.clone(),
        role: node.role,
        scope_paths,
        dir_prefixes,
        csr_nodes,
        blast_weight,
    }
}

/// Checks whether two predicted node footprints overlap on file scopes,
/// directory prefixes, or expanded DevMap CSR blast-radius nodes.
///
/// Read-only `Verifier` nodes never conflict with other nodes.
pub fn footprints_overlap(
    a: &PredictedNodeFootprint,
    b: &PredictedNodeFootprint,
) -> (bool, Vec<String>, usize) {
    if a.role != NodeRole::Author || b.role != NodeRole::Author {
        return (false, Vec::new(), 0);
    }
    let mut overlapping_scopes = BTreeSet::new();

    for p in a.scope_paths.intersection(&b.scope_paths) {
        overlapping_scopes.insert(p.clone());
    }
    for d in a.dir_prefixes.intersection(&b.dir_prefixes) {
        overlapping_scopes.insert(d.clone());
    }
    for d in &a.dir_prefixes {
        for p in &b.scope_paths {
            if p.starts_with(d) {
                overlapping_scopes.insert(p.clone());
            }
        }
        for d2 in &b.dir_prefixes {
            if d2.starts_with(d) || d.starts_with(d2) {
                overlapping_scopes.insert(d.clone());
            }
        }
    }
    for d in &b.dir_prefixes {
        for p in &a.scope_paths {
            if p.starts_with(d) {
                overlapping_scopes.insert(p.clone());
            }
        }
    }

    let overlapping_csr = a.csr_nodes.intersection(&b.csr_nodes).count();
    let has_overlap = !overlapping_scopes.is_empty() || overlapping_csr > 0;
    (
        has_overlap,
        overlapping_scopes.into_iter().collect(),
        overlapping_csr,
    )
}

/// Partitions dependency-eligible `Pending` nodes in `dag` into non-overlapping
/// blast-radius cohorts so disjoint authors launch immediately and conflicting
/// authors serialize cleanly.
pub fn partition_ready_nodes_by_blast_radius(
    dag: &CampaignDag,
    csr_opt: Option<&devmap_store::CsrGraphReader>,
    store_opt: Option<&devmap_store::Store>,
    config: &BlastRadiusRoutingConfig,
) -> Result<BlastRadiusSchedulePlan, TaskRoutingError> {
    require_runtime_flag()?;

    let running_count = dag.running_count();
    let available_slots = dag.max_concurrency.saturating_sub(running_count);

    let status_by_id: BTreeMap<&str, NodeStatus> = dag
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.status))
        .collect();

    let mut predicted_footprints: BTreeMap<String, PredictedNodeFootprint> = BTreeMap::new();
    let mut running_authors: Vec<String> = Vec::new();
    let mut eligible_nodes: Vec<&CampaignNode> = Vec::new();

    for node in &dag.nodes {
        match node.status {
            NodeStatus::Running => {
                let fp = predict_node_footprint(node, csr_opt, store_opt, config);
                if node.role == NodeRole::Author {
                    running_authors.push(node.id.clone());
                }
                predicted_footprints.insert(node.id.clone(), fp);
            }
            NodeStatus::Pending => {
                let all_deps_passed = node
                    .depends_on
                    .iter()
                    .all(|dep| status_by_id.get(dep.as_str()) == Some(&NodeStatus::Passed));
                if all_deps_passed {
                    let fp = predict_node_footprint(node, csr_opt, store_opt, config);
                    predicted_footprints.insert(node.id.clone(), fp);
                    eligible_nodes.push(node);
                }
            }
            _ => {}
        }
    }

    // Deterministic ordering: Verifiers first (non-conflicting), then Authors
    // ordered by (blast_weight, node_id) when `prefer_smallest_blast_first` is enabled.
    eligible_nodes.sort_by(|a, b| {
        let role_rank = |r: NodeRole| match r {
            NodeRole::Verifier => 0u8,
            NodeRole::Author => 1u8,
        };
        let ra = role_rank(a.role);
        let rb = role_rank(b.role);
        if ra != rb {
            return ra.cmp(&rb);
        }
        if config.prefer_smallest_blast_first {
            let wa = predicted_footprints
                .get(&a.id)
                .map(|f| f.blast_weight)
                .unwrap_or(0);
            let wb = predicted_footprints
                .get(&b.id)
                .map(|f| f.blast_weight)
                .unwrap_or(0);
            wa.cmp(&wb).then_with(|| a.id.cmp(&b.id))
        } else {
            a.id.cmp(&b.id)
        }
    });

    // Partition eligible nodes into conflict-free waves (cohorts).
    // Wave 0 must also be disjoint from currently Running author nodes.
    let mut selected_cohort: Vec<String> = Vec::new();
    let mut deferred_conflicts: Vec<DeferredConflict> = Vec::new();
    let mut remaining: Vec<String> = eligible_nodes.iter().map(|n| n.id.clone()).collect();
    let mut serialized_cohorts: Vec<Vec<String>> = Vec::new();

    let mut wave_idx = 0usize;
    while !remaining.is_empty() {
        let mut wave: Vec<String> = Vec::new();
        let mut next_remaining: Vec<String> = Vec::new();

        for nid in remaining {
            let fp = &predicted_footprints[&nid];
            let mut conflicts_with = Vec::new();
            let mut overlapping_scopes = BTreeSet::new();
            let mut overlapping_csr = 0usize;

            // Wave 0 checks against currently Running author nodes too.
            if wave_idx == 0 {
                for running_id in &running_authors {
                    let rfp = &predicted_footprints[running_id];
                    let (hit, scopes, csr_ov) = footprints_overlap(fp, rfp);
                    if hit {
                        conflicts_with.push(running_id.clone());
                        overlapping_scopes.extend(scopes);
                        overlapping_csr += csr_ov;
                    }
                }
            }

            // Check against nodes already placed in this wave.
            for placed_id in &wave {
                let pfp = &predicted_footprints[placed_id];
                let (hit, scopes, csr_ov) = footprints_overlap(fp, pfp);
                if hit {
                    conflicts_with.push(placed_id.clone());
                    overlapping_scopes.extend(scopes);
                    overlapping_csr += csr_ov;
                }
            }

            if conflicts_with.is_empty() {
                wave.push(nid);
            } else {
                if wave_idx == 0 {
                    deferred_conflicts.push(DeferredConflict {
                        node_id: nid.clone(),
                        conflicts_with,
                        overlapping_scopes: overlapping_scopes.into_iter().collect(),
                        overlapping_csr_nodes: overlapping_csr,
                    });
                }
                next_remaining.push(nid);
            }
        }

        if wave_idx == 0 {
            selected_cohort = wave.iter().take(available_slots).cloned().collect();
        }

        if wave.is_empty() {
            // Every remaining node conflicted with a currently running node in wave 0;
            // advance to wave 1 where running nodes are assumed completed so we can
            // still emit deterministic future cohorts.
            if wave_idx == 0 {
                wave_idx += 1;
                remaining = next_remaining;
                continue;
            }
            // Defensive break (cannot happen in wave >= 1 because the first node has
            // nothing in `wave` to conflict with).
            break;
        }

        serialized_cohorts.push(wave);
        remaining = next_remaining;
        wave_idx += 1;
    }

    Ok(BlastRadiusSchedulePlan {
        selected_cohort,
        deferred_conflicts,
        predicted_footprints,
        serialized_cohorts,
    })
}
