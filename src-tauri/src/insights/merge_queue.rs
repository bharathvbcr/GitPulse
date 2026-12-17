//! N-by-N DevMap merge-queue planner built on the vendored `devmap-store` CSR
//! sidecar and `devmap-query` overlay bitmap.
//!
//! Computes each target's dirty CSR node bitmap once per planning call from its
//! **pinned revision** (keeping display labels separate from git revisions so a
//! moving branch ref cannot skew planning), evaluates reverse blast radius over
//! the CSR graph, builds an N-by-N semantic + optional external (`git merge-tree`)
//! conflict matrix, scores merge risk deterministically, sorts targets
//! lowest-risk-first with topological tie-breaking, and partitions targets into
//! zero-conflict compatible landing batches.
//!
//! Fail-closed: when the CSR sidecar is missing/stale, the base revision cannot
//! be resolved, or the target list/budget is truncated, returns
//! `status = "degraded"`, `verified = false`, and `has_conflicts = None` so
//! callers fall back safely to `git merge-tree` and FIFO ordering.

use crate::engine::git_cli::git_captured;
use devmap_query::overlay::RoaringBitmap;
use devmap_store::csr::IncrementalDigestEngine;
use devmap_store::{CsrGraphReader, Store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

/// Default maximum targets accepted in a single merge-queue plan.
pub const DEFAULT_MERGE_QUEUE_MAX_TARGETS: usize = 32;
/// Hard ceiling on targets analyzed in a single merge-queue plan.
pub const MAX_MERGE_QUEUE_TARGETS: usize = 32;
/// Default wall-clock budget in milliseconds for a single merge-queue plan.
pub const DEFAULT_MERGE_QUEUE_BUDGET_MS: u64 = 15_000;
/// Default diagnostic entries cap per conflict edge category.
pub const DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT: usize = 16;
/// Hard cap on diagnostic entries per conflict edge category.
pub const MAX_MERGE_QUEUE_DIAGNOSTICS_LIMIT: usize = 64;

const BLAST_MAX_DEPTH: usize = 3;
const BLAST_NODE_CAP: usize = 512;

/// One lane/branch submitted for merge-queue planning.
///
/// Separates the human-readable `label` (e.g. branch name) from the pinned git
/// revision `rev` (typically a full commit OID) so a branch moving after queue
/// admission cannot cause the planner to analyze a different commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeQueueTarget {
    pub label: String,
    pub rev: String,
}

/// Resolved symbol identity referenced in conflict diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticSymbolRef {
    pub node_id: u32,
    pub name: String,
    pub file_path: String,
}

/// Directed 1-hop caller -> callee link between two conflicting targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticSymbolLink {
    pub caller: SemanticSymbolRef,
    pub callee: SemanticSymbolRef,
}

/// External (non-CSR) conflict pair supplied by a caller such as `git merge-tree`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalConflictPair {
    pub target_a: String,
    pub target_b: String,
    #[serde(default = "default_external_conflict_source")]
    pub source: String,
    #[serde(default)]
    pub paths: Vec<String>,
}

fn default_external_conflict_source() -> String {
    "git_merge_tree".to_string()
}

/// Options controlling [`plan_merge_queue`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueuePlanOptions {
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default = "default_diagnostics_limit")]
    pub limit: usize,
    #[serde(default = "default_max_targets")]
    pub max_targets: usize,
    #[serde(default = "default_budget_ms")]
    pub budget_ms: u64,
    #[serde(default)]
    pub external_conflicts: Vec<ExternalConflictPair>,
    /// Optional explicit hot-file paths per target (keyed by target label).
    #[serde(default)]
    pub hot_files: BTreeMap<String, Vec<String>>,
}

fn default_diagnostics_limit() -> usize {
    DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT
}

fn default_max_targets() -> usize {
    DEFAULT_MERGE_QUEUE_MAX_TARGETS
}

fn default_budget_ms() -> u64 {
    DEFAULT_MERGE_QUEUE_BUDGET_MS
}

impl Default for MergeQueuePlanOptions {
    fn default() -> Self {
        Self {
            base_ref: None,
            limit: DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT,
            max_targets: DEFAULT_MERGE_QUEUE_MAX_TARGETS,
            budget_ms: DEFAULT_MERGE_QUEUE_BUDGET_MS,
            external_conflicts: Vec::new(),
            hot_files: BTreeMap::new(),
        }
    }
}

/// One conflicting pair in the N-by-N merge-queue conflict matrix.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueueConflictEdge {
    pub target_a: String,
    pub target_b: String,
    /// Primary relation: `"same_csr_node"`, `"path_add_add_collision"`,
    /// `"caller_callee_1hop"`, or `"git_merge_tree"`.
    pub relation: String,
    pub direct_symbol_overlap: usize,
    pub path_add_add_collisions: usize,
    pub caller_callee_links: usize,
    pub git_merge_tree_conflict: bool,
    #[serde(default)]
    pub direct_symbols: Vec<SemanticSymbolRef>,
    #[serde(default)]
    pub added_path_collisions: Vec<String>,
    #[serde(default)]
    pub caller_callee_edges: Vec<SemanticSymbolLink>,
    #[serde(default)]
    pub merge_tree_paths: Vec<String>,
    /// Optional 1-hop dependency direction (`"a_calls_b"`, `"b_calls_a"`, or `"bidirectional"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

/// Deterministic merge risk summary for one target in the queue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueueTargetRisk {
    pub target: String,
    pub merge_base: String,
    pub risk_score: u64,
    pub risk_tier: String,
    pub blast_radius: usize,
    pub conflict_degree: usize,
    pub touched_symbols: usize,
    pub hot_file_overlap: usize,
    pub batch_index: usize,
    pub rank: usize,
}

/// A zero-conflict compatible batch of targets that can land together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompatibleBatch {
    pub batch_index: usize,
    pub targets: Vec<String>,
    pub max_risk_score: u64,
    pub total_risk_score: u64,
}

/// Full N-by-N DevMap merge-queue planning report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueuePlanReport {
    /// `"clean"`, `"conflicts"`, or `"degraded"`.
    pub status: String,
    pub verified: bool,
    pub csr_graph_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csr_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_note: Option<String>,
    pub has_conflicts: Option<bool>,
    pub targets_requested: usize,
    pub targets_analyzed: usize,
    pub truncated: bool,
    pub targets: Vec<MergeQueueTargetRisk>,
    pub recommended_order: Vec<String>,
    pub conflict_matrix: Vec<MergeQueueConflictEdge>,
    pub compatible_batches: Vec<CompatibleBatch>,
}

impl MergeQueuePlanReport {
    /// Construct a fail-closed degraded plan (`verified = false`, `has_conflicts = None`).
    pub fn degraded(targets_requested: usize, reason: impl Into<String>) -> Self {
        Self {
            status: "degraded".to_string(),
            verified: false,
            csr_graph_available: false,
            csr_generation: None,
            base_head_sha: None,
            degraded_reason: Some(reason.into()),
            diagnostic_note: None,
            has_conflicts: None,
            targets_requested,
            targets_analyzed: 0,
            truncated: false,
            targets: Vec::new(),
            recommended_order: Vec::new(),
            conflict_matrix: Vec::new(),
            compatible_batches: Vec::new(),
        }
    }
}

struct TargetDirtyState {
    label: String,
    merge_base: String,
    dirty_bitmap: RoaringBitmap,
    dirty_nodes: Vec<u32>,
    touched_files: BTreeSet<String>,
    added_paths: BTreeSet<String>,
    blast_radius: usize,
}

struct CsrSymbolLookup {
    file_to_nodes: HashMap<String, Vec<u32>>,
    node_info: HashMap<u32, (String, String)>,
    reverse_adj: Vec<Vec<u32>>,
}

impl CsrSymbolLookup {
    fn build(store: &Store, csr: &CsrGraphReader) -> Self {
        let node_count = csr.node_count();
        let mut by_file_hash: HashMap<u64, Vec<u32>> = HashMap::new();
        let mut by_name_hash: HashMap<u64, Vec<u32>> = HashMap::new();
        let mut reverse_adj: Vec<Vec<u32>> = vec![Vec::new(); node_count];

        for id in 0..(node_count as u32) {
            if let Some(rec) = csr.node(id) {
                if rec.file_path_hash != 0 {
                    by_file_hash.entry(rec.file_path_hash).or_default().push(id);
                }
                if rec.name_hash != 0 {
                    by_name_hash.entry(rec.name_hash).or_default().push(id);
                }
            }
            for &dst in csr.outgoing_edges(id) {
                if (dst as usize) < node_count {
                    reverse_adj[dst as usize].push(id);
                }
            }
        }
        for callers in &mut reverse_adj {
            callers.sort_unstable();
            callers.dedup();
        }

        let mut file_to_nodes: HashMap<String, Vec<u32>> = HashMap::new();
        let mut node_info: HashMap<u32, (String, String)> = HashMap::new();

        if let Ok(symbols) = store.all_symbols() {
            for sym in symbols {
                let path = normalize_git_path(&sym.path);
                let name_hash = IncrementalDigestEngine::hash_bytes(sym.qualified_name.as_bytes());
                let file_hash = IncrementalDigestEngine::hash_bytes(path.as_bytes());

                if let Some(ids) = by_name_hash.get(&name_hash) {
                    for &id in ids {
                        let matches_file = csr
                            .node(id)
                            .map(|r| r.file_path_hash == 0 || r.file_path_hash == file_hash)
                            .unwrap_or(false);
                        if matches_file {
                            file_to_nodes.entry(path.clone()).or_default().push(id);
                            node_info
                                .entry(id)
                                .or_insert_with(|| (sym.qualified_name.clone(), path.clone()));
                        }
                    }
                }

                if let Some(ids) = by_file_hash.get(&file_hash) {
                    let entry = file_to_nodes.entry(path.clone()).or_default();
                    for &id in ids {
                        entry.push(id);
                    }
                }
            }
        }

        for nodes in file_to_nodes.values_mut() {
            nodes.sort_unstable();
            nodes.dedup();
        }

        Self {
            file_to_nodes,
            node_info,
            reverse_adj,
        }
    }

    fn nodes_for_file(&self, path: &str, csr: &CsrGraphReader) -> Vec<u32> {
        if let Some(nodes) = self.file_to_nodes.get(path) {
            return nodes.clone();
        }
        // Fallback: direct file_path_hash match in CSR even when SQLite symbols omit it.
        let file_hash = IncrementalDigestEngine::hash_bytes(path.as_bytes());
        let mut out = Vec::new();
        for id in 0..(csr.node_count() as u32) {
            if let Some(rec) = csr.node(id) {
                if rec.file_path_hash == file_hash {
                    out.push(id);
                }
            }
        }
        out
    }

    fn symbol_ref(&self, node_id: u32) -> SemanticSymbolRef {
        if let Some((name, file_path)) = self.node_info.get(&node_id) {
            SemanticSymbolRef {
                node_id,
                name: name.clone(),
                file_path: file_path.clone(),
            }
        } else {
            SemanticSymbolRef {
                node_id,
                name: format!("node:{node_id}"),
                file_path: String::new(),
            }
        }
    }

    fn reverse_blast_radius(&self, seeds: &[u32]) -> usize {
        if seeds.is_empty() {
            return 0;
        }
        let mut visited: BTreeSet<u32> = BTreeSet::new();
        let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
        for &s in seeds {
            if visited.insert(s) {
                queue.push_back((s, 0));
            }
        }
        let seed_count = visited.len();
        while let Some((node, depth)) = queue.pop_front() {
            if depth >= BLAST_MAX_DEPTH || visited.len() >= BLAST_NODE_CAP {
                break;
            }
            if let Some(callers) = self.reverse_adj.get(node as usize) {
                for &caller in callers {
                    if visited.insert(caller) {
                        if visited.len() >= BLAST_NODE_CAP {
                            break;
                        }
                        queue.push_back((caller, depth + 1));
                    }
                }
            }
        }
        visited.len().saturating_sub(seed_count)
    }
}

fn normalize_git_path(path: &str) -> String {
    path.trim().trim_start_matches("./").replace('\\', "/")
}

fn git_rev_parse_commit(repo_root: &Path, rev: &str) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    let out = git_captured(repo_root, &["rev-parse", "--verify", &spec])
        .map_err(|e| format!("git rev-parse {rev}: {}", e.message()))?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("cannot resolve commit {rev}: {stderr}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_merge_base(repo_root: &Path, base_sha: &str, target_rev: &str) -> Result<String, String> {
    let out = git_captured(repo_root, &["merge-base", base_sha, target_rev])
        .map_err(|e| format!("git merge-base {base_sha} {target_rev}: {}", e.message()))?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git merge-base failed for {target_rev}: {stderr}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_diff_name_status(
    repo_root: &Path,
    merge_base: &str,
    target_rev: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let out = git_captured(
        repo_root,
        &["diff", "--name-status", "-z", merge_base, target_rev],
    )
    .map_err(|e| format!("git diff --name-status for {target_rev}: {}", e.message()))?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git diff --name-status failed: {stderr}"));
    }

    let mut touched = BTreeSet::new();
    let mut added = BTreeSet::new();

    let mut tokens = out.stdout.split(|&b| b == 0).filter(|tok| !tok.is_empty());

    while let Some(status_bytes) = tokens.next() {
        let status = String::from_utf8_lossy(status_bytes);
        let code = status.chars().next().unwrap_or('M');
        match code {
            'R' | 'C' => {
                let old_path = tokens
                    .next()
                    .map(|b| normalize_git_path(&String::from_utf8_lossy(b)));
                let new_path = tokens
                    .next()
                    .map(|b| normalize_git_path(&String::from_utf8_lossy(b)));
                if let Some(p) = old_path.filter(|p| !p.is_empty()) {
                    touched.insert(p);
                }
                if let Some(p) = new_path.filter(|p| !p.is_empty()) {
                    touched.insert(p.clone());
                    if code == 'C' {
                        added.insert(p);
                    }
                }
            }
            'A' => {
                if let Some(p) = tokens
                    .next()
                    .map(|b| normalize_git_path(&String::from_utf8_lossy(b)))
                    .filter(|p| !p.is_empty())
                {
                    touched.insert(p.clone());
                    added.insert(p);
                }
            }
            _ => {
                if let Some(p) = tokens
                    .next()
                    .map(|b| normalize_git_path(&String::from_utf8_lossy(b)))
                    .filter(|p| !p.is_empty())
                {
                    touched.insert(p);
                }
            }
        }
    }

    Ok((touched, added))
}

/// Plan an N-by-N merge queue across `targets` using the vendored `devmap-store`
/// CSR sidecar and optional external `git merge-tree` conflict edges.
pub fn plan_merge_queue(
    repo_root: &Path,
    store: &Store,
    targets: &[MergeQueueTarget],
    opts: &MergeQueuePlanOptions,
) -> Result<MergeQueuePlanReport, String> {
    let targets_requested = targets.len();
    let max_targets = opts.max_targets.clamp(1, MAX_MERGE_QUEUE_TARGETS);
    let diag_limit = opts.limit.clamp(1, MAX_MERGE_QUEUE_DIAGNOSTICS_LIMIT);
    let budget = Duration::from_millis(opts.budget_ms.max(100));
    let started = Instant::now();

    if targets.len() > max_targets {
        let mut report = MergeQueuePlanReport::degraded(
            targets_requested,
            format!(
                "requested {targets_requested} targets exceeds max_targets cap ({max_targets})"
            ),
        );
        report.truncated = true;
        return Ok(report);
    }

    let csr = match store.open_latest_csr_sidecar() {
        Ok(Some(reader)) => reader,
        Ok(None) => {
            return Ok(MergeQueuePlanReport::degraded(
                targets_requested,
                "DevMap CSR sidecar is not available for the latest generation",
            ));
        }
        Err(err) => {
            return Ok(MergeQueuePlanReport::degraded(
                targets_requested,
                format!("failed to open DevMap CSR sidecar: {err}"),
            ));
        }
    };

    let csr_generation = csr.generation();
    let base_ref = opts.base_ref.as_deref().unwrap_or("HEAD");
    let base_sha = match git_rev_parse_commit(repo_root, base_ref) {
        Ok(sha) => sha,
        Err(err) => {
            let mut report = MergeQueuePlanReport::degraded(
                targets_requested,
                format!("cannot resolve base revision {base_ref:?}: {err}"),
            );
            report.csr_graph_available = true;
            report.csr_generation = Some(csr_generation);
            return Ok(report);
        }
    };

    let lookup = CsrSymbolLookup::build(store, &csr);

    let mut states: Vec<TargetDirtyState> = Vec::with_capacity(targets.len());
    for target in targets {
        if started.elapsed() >= budget {
            let mut report = MergeQueuePlanReport::degraded(
                targets_requested,
                "wall-clock budget exhausted while collecting target deltas",
            );
            report.csr_graph_available = true;
            report.csr_generation = Some(csr_generation);
            report.base_head_sha = Some(base_sha);
            report.targets_analyzed = states.len();
            report.truncated = true;
            return Ok(report);
        }

        let pinned_sha = match git_rev_parse_commit(repo_root, &target.rev) {
            Ok(sha) => sha,
            Err(err) => {
                let mut report = MergeQueuePlanReport::degraded(
                    targets_requested,
                    format!(
                        "cannot resolve target {:?} ({:?}): {err}",
                        target.label, target.rev
                    ),
                );
                report.csr_graph_available = true;
                report.csr_generation = Some(csr_generation);
                report.base_head_sha = Some(base_sha);
                return Ok(report);
            }
        };

        let merge_base = match git_merge_base(repo_root, &base_sha, &pinned_sha) {
            Ok(mb) => mb,
            Err(err) => {
                let mut report = MergeQueuePlanReport::degraded(
                    targets_requested,
                    format!("cannot resolve merge-base for {:?}: {err}", target.label),
                );
                report.csr_graph_available = true;
                report.csr_generation = Some(csr_generation);
                report.base_head_sha = Some(base_sha);
                return Ok(report);
            }
        };

        let (touched_files, added_paths) =
            match git_diff_name_status(repo_root, &merge_base, &pinned_sha) {
                Ok(pair) => pair,
                Err(err) => {
                    let mut report = MergeQueuePlanReport::degraded(
                        targets_requested,
                        format!("cannot diff target {:?}: {err}", target.label),
                    );
                    report.csr_graph_available = true;
                    report.csr_generation = Some(csr_generation);
                    report.base_head_sha = Some(base_sha);
                    return Ok(report);
                }
            };

        let mut dirty_bitmap = RoaringBitmap::new();
        for file in &touched_files {
            for node_id in lookup.nodes_for_file(file, &csr) {
                dirty_bitmap.insert(node_id);
            }
        }
        let dirty_nodes = dirty_bitmap.to_vec();
        let blast_radius = lookup.reverse_blast_radius(&dirty_nodes);

        states.push(TargetDirtyState {
            label: target.label.clone(),
            merge_base,
            dirty_bitmap,
            dirty_nodes,
            touched_files,
            added_paths,
            blast_radius,
        });
    }

    // Index external conflict pairs by normalized unordered (a, b) key.
    let mut external_by_pair: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    for ext in &opts.external_conflicts {
        let key = if ext.target_a <= ext.target_b {
            (ext.target_a.clone(), ext.target_b.clone())
        } else {
            (ext.target_b.clone(), ext.target_a.clone())
        };
        let entry = external_by_pair.entry(key).or_default();
        for p in &ext.paths {
            entry.insert(normalize_git_path(p));
        }
    }

    let n = states.len();
    let mut conflict_matrix: Vec<MergeQueueConflictEdge> = Vec::new();
    let mut conflict_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    // Directed 1-hop dependency edges: (callee_idx -> caller_idx) means callee should land before caller.
    let mut topo_after: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut topo_indegree: Vec<usize> = vec![0; n];

    for i in 0..n {
        for j in (i + 1)..n {
            if started.elapsed() >= budget {
                let mut report = MergeQueuePlanReport::degraded(
                    targets_requested,
                    "wall-clock budget exhausted while building conflict matrix",
                );
                report.csr_graph_available = true;
                report.csr_generation = Some(csr_generation);
                report.base_head_sha = Some(base_sha);
                report.targets_analyzed = n;
                report.truncated = true;
                return Ok(report);
            }

            let a = &states[i];
            let b = &states[j];

            // 1. Direct symbol overlap (same CSR node touched by both targets).
            let mut direct_symbols = Vec::new();
            let mut direct_symbol_overlap = 0usize;
            for &node_id in &a.dirty_nodes {
                if b.dirty_bitmap.contains(node_id) {
                    direct_symbol_overlap += 1;
                    if direct_symbols.len() < diag_limit {
                        direct_symbols.push(lookup.symbol_ref(node_id));
                    }
                }
            }

            // 2. Added-path add-add collisions.
            let mut added_path_collisions = Vec::new();
            let mut path_add_add_collisions = 0usize;
            for path in a.added_paths.intersection(&b.added_paths) {
                path_add_add_collisions += 1;
                if added_path_collisions.len() < diag_limit {
                    added_path_collisions.push(path.clone());
                }
            }

            // 3. 1-hop caller-callee links across CSR outgoing edges.
            let mut caller_callee_edges = Vec::new();
            let mut a_calls_b = false;
            let mut b_calls_a = false;
            let mut caller_callee_links = 0usize;

            for &u in &a.dirty_nodes {
                for &v in csr.outgoing_edges(u) {
                    if b.dirty_bitmap.contains(v) && !a.dirty_bitmap.contains(v) {
                        a_calls_b = true;
                        caller_callee_links += 1;
                        if caller_callee_edges.len() < diag_limit {
                            caller_callee_edges.push(SemanticSymbolLink {
                                caller: lookup.symbol_ref(u),
                                callee: lookup.symbol_ref(v),
                            });
                        }
                    }
                }
            }
            for &u in &b.dirty_nodes {
                for &v in csr.outgoing_edges(u) {
                    if a.dirty_bitmap.contains(v) && !b.dirty_bitmap.contains(v) {
                        b_calls_a = true;
                        caller_callee_links += 1;
                        if caller_callee_edges.len() < diag_limit {
                            caller_callee_edges.push(SemanticSymbolLink {
                                caller: lookup.symbol_ref(u),
                                callee: lookup.symbol_ref(v),
                            });
                        }
                    }
                }
            }

            let direction = match (a_calls_b, b_calls_a) {
                (true, true) => Some("bidirectional".to_string()),
                (true, false) => Some("a_calls_b".to_string()),
                (false, true) => Some("b_calls_a".to_string()),
                (false, false) => None,
            };

            // 4. External git merge-tree conflict pair.
            let pair_key = if a.label <= b.label {
                (a.label.clone(), b.label.clone())
            } else {
                (b.label.clone(), a.label.clone())
            };
            let ext_paths = external_by_pair.get(&pair_key);
            let git_merge_tree_conflict = ext_paths.is_some();
            let merge_tree_paths: Vec<String> = ext_paths
                .map(|s| s.iter().take(diag_limit).cloned().collect())
                .unwrap_or_default();

            let has_edge = direct_symbol_overlap > 0
                || path_add_add_collisions > 0
                || caller_callee_links > 0
                || git_merge_tree_conflict;

            if has_edge {
                let relation = if direct_symbol_overlap > 0 {
                    "same_csr_node"
                } else if path_add_add_collisions > 0 {
                    "path_add_add_collision"
                } else if git_merge_tree_conflict {
                    "git_merge_tree"
                } else {
                    "caller_callee_1hop"
                };

                conflict_adj[i].insert(j);
                conflict_adj[j].insert(i);

                match direction.as_deref() {
                    Some("a_calls_b") => {
                        // b is callee, a is caller => prefer b before a
                        if topo_after[j].insert(i) {
                            topo_indegree[i] += 1;
                        }
                    }
                    Some("b_calls_a") => {
                        // a is callee, b is caller => prefer a before b
                        if topo_after[i].insert(j) {
                            topo_indegree[j] += 1;
                        }
                    }
                    _ => {}
                }

                conflict_matrix.push(MergeQueueConflictEdge {
                    target_a: a.label.clone(),
                    target_b: b.label.clone(),
                    relation: relation.to_string(),
                    direct_symbol_overlap,
                    path_add_add_collisions,
                    caller_callee_links,
                    git_merge_tree_conflict,
                    direct_symbols,
                    added_path_collisions,
                    caller_callee_edges,
                    merge_tree_paths,
                    direction,
                });
            }
        }
    }

    // Compute per-target risk scores.
    let mut hot_file_overlaps = vec![0usize; n];
    for i in 0..n {
        if let Some(hot) = opts.hot_files.get(&states[i].label) {
            let hot_set: BTreeSet<String> = hot.iter().map(|p| normalize_git_path(p)).collect();
            let mut overlap = 0usize;
            for (j, other) in states.iter().enumerate() {
                if i == j {
                    continue;
                }
                if other.touched_files.iter().any(|p| hot_set.contains(p)) {
                    overlap += 1;
                }
            }
            hot_file_overlaps[i] = overlap;
        }
    }

    let mut risk_scores = vec![0u64; n];
    for i in 0..n {
        let conflict_degree = conflict_adj[i].len() as u64;
        let blast = states[i].blast_radius as u64;
        let hot = hot_file_overlaps[i] as u64;
        let touched = states[i].dirty_nodes.len() as u64;
        risk_scores[i] = conflict_degree * 100 + blast * 10 + hot * 25 + touched;
    }

    // Deterministic lowest-risk-first ordering with Kahn topological tie-breaking
    // (callees before callers when a directed 1-hop edge exists without cycle).
    let mut remaining: BTreeSet<usize> = (0..n).collect();
    let mut indegree = topo_indegree.clone();
    let mut ordered_indices: Vec<usize> = Vec::with_capacity(n);

    while !remaining.is_empty() {
        let ready: Vec<usize> = remaining
            .iter()
            .copied()
            .filter(|&idx| indegree[idx] == 0)
            .collect();
        let pool = if ready.is_empty() {
            remaining.iter().copied().collect()
        } else {
            ready
        };
        let next = pool
            .into_iter()
            .min_by(|&a, &b| {
                risk_scores[a]
                    .cmp(&risk_scores[b])
                    .then_with(|| states[a].label.cmp(&states[b].label))
            })
            .expect("remaining is non-empty");
        remaining.remove(&next);
        ordered_indices.push(next);
        for &dependent in &topo_after[next] {
            indegree[dependent] = indegree[dependent].saturating_sub(1);
        }
    }

    // Greedily partition targets in recommended order into zero-conflict compatible batches.
    let mut batch_members: Vec<Vec<usize>> = Vec::new();
    let mut target_batch: Vec<usize> = vec![0; n];

    for &idx in &ordered_indices {
        let mut placed = None;
        for (b_idx, members) in batch_members.iter_mut().enumerate() {
            let conflicts_with_batch = members.iter().any(|&m| conflict_adj[idx].contains(&m));
            if !conflicts_with_batch {
                members.push(idx);
                placed = Some(b_idx);
                break;
            }
        }
        let assigned = match placed {
            Some(b_idx) => b_idx,
            None => {
                let b_idx = batch_members.len();
                batch_members.push(vec![idx]);
                b_idx
            }
        };
        target_batch[idx] = assigned;
    }

    let compatible_batches: Vec<CompatibleBatch> = batch_members
        .iter()
        .enumerate()
        .map(|(batch_index, members)| {
            let max_risk_score = members
                .iter()
                .map(|&idx| risk_scores[idx])
                .max()
                .unwrap_or(0);
            let total_risk_score = members.iter().map(|&idx| risk_scores[idx]).sum();
            CompatibleBatch {
                batch_index,
                targets: members
                    .iter()
                    .map(|&idx| states[idx].label.clone())
                    .collect(),
                max_risk_score,
                total_risk_score,
            }
        })
        .collect();

    let recommended_order: Vec<String> = ordered_indices
        .iter()
        .map(|&idx| states[idx].label.clone())
        .collect();

    let target_risks: Vec<MergeQueueTargetRisk> = ordered_indices
        .iter()
        .enumerate()
        .map(|(rank, &idx)| {
            let score = risk_scores[idx];
            let conflict_degree = conflict_adj[idx].len();
            let risk_tier = if score >= 200 || conflict_degree >= 2 {
                "high"
            } else if score >= 50 || conflict_degree == 1 {
                "medium"
            } else {
                "low"
            };
            MergeQueueTargetRisk {
                target: states[idx].label.clone(),
                merge_base: states[idx].merge_base.clone(),
                risk_score: score,
                risk_tier: risk_tier.to_string(),
                blast_radius: states[idx].blast_radius,
                conflict_degree,
                touched_symbols: states[idx].dirty_nodes.len(),
                hot_file_overlap: hot_file_overlaps[idx],
                batch_index: target_batch[idx],
                rank: rank + 1,
            }
        })
        .collect();

    let has_conflicts = !conflict_matrix.is_empty();
    let status = if has_conflicts { "conflicts" } else { "clean" };

    Ok(MergeQueuePlanReport {
        status: status.to_string(),
        verified: true,
        csr_graph_available: true,
        csr_generation: Some(csr_generation),
        base_head_sha: Some(base_sha),
        degraded_reason: None,
        diagnostic_note: None,
        has_conflicts: Some(has_conflicts),
        targets_requested,
        targets_analyzed: n,
        truncated: false,
        targets: target_risks,
        recommended_order,
        conflict_matrix,
        compatible_batches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degraded_helper_fails_closed() {
        let report = MergeQueuePlanReport::degraded(3, "missing csr");
        assert_eq!(report.status, "degraded");
        assert!(!report.verified);
        assert!(!report.csr_graph_available);
        assert_eq!(report.has_conflicts, None);
        assert_eq!(report.targets_requested, 3);
        assert_eq!(report.degraded_reason.as_deref(), Some("missing csr"));
    }

    #[test]
    fn plan_degrades_when_exceeding_max_targets() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("index.sqlite");
        let store = Store::open(&db_path).unwrap();
        let targets: Vec<MergeQueueTarget> = (0..33)
            .map(|i| MergeQueueTarget {
                label: format!("lane-{i}"),
                rev: "HEAD".to_string(),
            })
            .collect();
        let report = plan_merge_queue(
            dir.path(),
            &store,
            &targets,
            &MergeQueuePlanOptions::default(),
        )
        .unwrap();
        assert_eq!(report.status, "degraded");
        assert!(!report.verified);
        assert!(report.truncated);
        assert_eq!(report.has_conflicts, None);
    }
}
