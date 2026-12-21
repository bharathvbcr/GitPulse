//! Cross-PR conflict detection and DevMap dependency ordering engine.
//!
//! Answers "in what order should these open pull requests land, and which pairs
//! conflict?" without modifying the user's working tree, branches, or object
//! database:
//!
//! 1. Lists open pull requests (capped at [`MAX_ORDER_PRS`]).
//! 2. Fetches each PR's `refs/pull/N/head` into an isolated per-call staging
//!    ref (`refs/gitpulse/pr-order/N-<pid>-<seq>`), cleaned up unconditionally
//!    on drop via [`StagingRefSet`].
//! 3. Runs bounded pairwise quarantined `git merge-tree --write-tree` checks
//!    reusing [`ObjectQuarantine::open_stream`] and [`MAX_MERGE_PAIRS`] with a
//!    hard wall-clock budget.
//! 4. Overlays local DevMap dependency edges (`code_graph.json` file imports,
//!    with `repo_map.json` subsystem fallback) onto each PR's changed files to
//!    produce a deterministic topological merge order, reporting dependency
//!    cycles and unindexed files honestly as warnings.

use super::orchestrate::{
    plan_dry_run_within, sync_pr_refs, PrDryRunPlan, PrMergeMethod, PrPlanRequest, PrSyncRequest,
};
use super::pr_coordinator::PrCoordinator;
use super::{
    discover_github_remote, gh_unavailable_reason, pick_named_github_remote, probe_gh_cli, run_gh,
    sanitize_gh_title,
};
use crate::devmap::repo_map::{load_repo_map, RepoMapDocument};
use crate::devmap::viz::code_graph_path;
use crate::engine::git_cli::{git_captured, git_text, git_text_network};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{refuse_partial_clone, MergeCandidate, ObjectQuarantine};
use crate::engine::validate_repo_git_safe;
use crate::insights::merge_conflicts::MAX_MERGE_PAIRS;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Hard cap on the number of open pull requests analyzed in one ordering call.
pub const MAX_ORDER_PRS: usize = 32;

/// Wall-clock budget for pairwise quarantined merges during cross-PR ordering.
const ORDER_TOTAL_BUDGET: Duration = Duration::from_secs(25);
const ORDER_PAIR_BUDGET: Duration = Duration::from_secs(5);

/// Maximum `code_graph.json` file size read into memory for dependency overlay.
const MAX_CODE_GRAPH_BYTES: u64 = 64 * 1024 * 1024;

/// One pairwise quarantined `git merge-tree` result between two open pull requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrConflictPair {
    pub pr_a: u64,
    pub pr_b: u64,
    /// `clean` | `conflict` | `unknown`.
    pub state: String,
    pub paths: Vec<String>,
    pub paths_total: usize,
    pub reason: Option<String>,
}

/// Directed DevMap dependency edge: `upstream_pr` should land before `downstream_pr`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDependencyEdge {
    pub upstream_pr: u64,
    pub downstream_pr: u64,
    /// `file_import` | `subsystem_neighbor`.
    pub basis: String,
    /// Sample file-level or subsystem-level dependency descriptions.
    pub evidence: Vec<String>,
}

/// One pull request's position and metadata in the computed merge order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrOrderEntry {
    pub number: u64,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub url: String,
    pub is_draft: bool,
    /// 1-based position in the recommended merge order.
    pub rank: usize,
    /// Upstream PR numbers that should land before this PR.
    pub depends_on: Vec<u64>,
    /// Peer PR numbers that have a file-level conflict with this PR.
    pub conflicts_with: Vec<u64>,
    pub changed_files_count: usize,
    pub unindexed_files_count: usize,
    pub in_cycle: bool,
    pub fetch_error: Option<String>,
}

/// Cross-PR conflict and DevMap topological merge ordering report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrOrderReport {
    pub ok: bool,
    pub available: bool,
    pub error: Option<String>,
    pub prs_total: usize,
    pub prs_analyzed: usize,
    pub pairs_total: usize,
    pub pairs_checked: usize,
    pub truncated: bool,
    pub devmap_available: bool,
    /// Recommended merge order (upstream PRs first).
    pub order: Vec<PrOrderEntry>,
    /// Pairwise conflict/unknown verdicts (and clean pairs).
    pub conflicts: Vec<PrConflictPair>,
    /// Directed dependency edges (`upstream_pr` -> `downstream_pr`).
    pub dependencies: Vec<PrDependencyEdge>,
    /// Pull request numbers participating in at least one dependency cycle.
    pub cycles: Vec<Vec<u64>>,
    /// Files modified by analyzed PRs that were absent from the DevMap index.
    pub unindexed_files: Vec<String>,
    pub warnings: Vec<String>,
    /// True when this report was served directly from the PrCoordinator cache.
    #[serde(default)]
    pub from_cache: bool,
    /// Optional hash-pinned dry-run merge and duplicate-closure plan, populated
    /// only when the caller opts in via `include_dry_run_plan: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run_plan: Option<PrDryRunPlan>,
    /// Convenience copy of `dry_run_plan.plan_hash` when `dry_run_plan` is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
}

impl PrOrderReport {
    fn unavailable(reason: impl Into<String>) -> Self {
        let msg = reason.into();
        Self {
            ok: false,
            available: false,
            error: Some(msg.clone()),
            prs_total: 0,
            prs_analyzed: 0,
            pairs_total: 0,
            pairs_checked: 0,
            truncated: false,
            devmap_available: false,
            order: Vec::new(),
            conflicts: Vec::new(),
            dependencies: Vec::new(),
            cycles: Vec::new(),
            unindexed_files: Vec::new(),
            warnings: vec![msg],
            from_cache: false,
            dry_run_plan: None,
            plan_hash: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GhOrderPr {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(default)]
    url: String,
}

/// Internal candidate PR with resolved local commit OID and changed files.
#[derive(Debug, Clone)]
pub(crate) struct OrderCandidate {
    pub number: u64,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub url: String,
    pub is_draft: bool,
    pub changed_files: Vec<String>,
    pub fetch_error: Option<String>,
}

/// RAII container for per-call staging refs (`refs/gitpulse/pr-order/...`).
/// Every created ref is unconditionally deleted when dropped (on success, error,
/// or panic), mirroring the isolation guarantee in `pr_worktree.rs`.
pub(crate) struct StagingRefSet {
    repo: PathBuf,
    refs: Vec<String>,
}

impl StagingRefSet {
    pub(crate) fn new(repo: PathBuf) -> Self {
        Self {
            repo,
            refs: Vec::new(),
        }
    }

    fn next_ref_name(number: u64) -> String {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        format!(
            "refs/gitpulse/pr-order/{number}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    pub(crate) fn fetch_pr_head(
        &mut self,
        remote_name: &str,
        number: u64,
    ) -> Result<String, String> {
        if remote_name.is_empty() || remote_name.starts_with('-') {
            return Err(format!("Unsafe remote name: {remote_name:?}"));
        }
        let ref_name = Self::next_ref_name(number);
        let refspec = format!("+refs/pull/{number}/head:{ref_name}");
        git_text_network(
            &self.repo,
            &["fetch", "--no-tags", "--", remote_name, &refspec],
        )
        .map_err(|e| e.into_message())?;
        self.refs.push(ref_name.clone());
        git_text(&self.repo, &["rev-parse", "--verify", &ref_name])
            .map(|s| s.trim().to_string())
            .map_err(|e| e.into_message())
    }

    #[cfg(test)]
    pub(crate) fn create_local_ref_for_test(
        &mut self,
        number: u64,
        target_oid: &str,
    ) -> Result<String, String> {
        let ref_name = Self::next_ref_name(number);
        git_text(&self.repo, &["update-ref", &ref_name, target_oid])
            .map_err(|e| e.into_message())?;
        self.refs.push(ref_name.clone());
        Ok(ref_name)
    }
}

impl Drop for StagingRefSet {
    fn drop(&mut self) {
        for ref_name in &self.refs {
            let _ = git_captured(&self.repo, &["update-ref", "-d", ref_name]);
        }
    }
}

/// File-level dependency graph loaded from DevMap's `code_graph.json` or
/// `repo_map.json` fallback.
#[derive(Debug, Default)]
pub(crate) struct DevmapDepGraph {
    pub available: bool,
    pub warning: Option<String>,
    /// All file paths indexed in the DevMap graph.
    pub indexed_files: HashSet<String>,
    /// `source_file -> { target_files it imports/depends on }`.
    pub file_imports: HashMap<String, HashSet<String>>,
    /// Fallback subsystem map (`area -> neighbor areas`).
    pub subsystem_neighbors: HashMap<String, HashSet<String>>,
    /// Fallback file -> subsystem area mapping.
    pub file_to_area: HashMap<String, String>,
}

fn normalize_graph_path(raw: &str) -> String {
    raw.trim().trim_start_matches("./").replace('\\', "/")
}

fn parse_code_graph_value(value: &Value) -> DevmapDepGraph {
    let mut graph = DevmapDepGraph {
        available: true,
        ..Default::default()
    };
    let mut node_id_to_file: HashMap<String, String> = HashMap::new();
    if let Some(nodes) = value.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            let id = node.get("id").and_then(Value::as_str).unwrap_or("");
            let path = node
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .unwrap_or(id);
            if !path.is_empty() {
                let norm = normalize_graph_path(path);
                graph.indexed_files.insert(norm.clone());
                if !id.is_empty() {
                    node_id_to_file.insert(id.to_string(), norm);
                }
            }
        }
    }
    if let Some(edges) = value.get("edges").and_then(Value::as_array) {
        for edge in edges {
            let kind = edge.get("kind").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "imports" | "calls" | "depends_on" | "uses") {
                continue;
            }
            let src_raw = edge.get("source").and_then(Value::as_str).unwrap_or("");
            let dst_raw = edge.get("target").and_then(Value::as_str).unwrap_or("");
            let src = node_id_to_file
                .get(src_raw)
                .cloned()
                .unwrap_or_else(|| normalize_graph_path(src_raw.split("::").next().unwrap_or("")));
            let dst = node_id_to_file
                .get(dst_raw)
                .cloned()
                .unwrap_or_else(|| normalize_graph_path(dst_raw.split("::").next().unwrap_or("")));
            if !src.is_empty() && !dst.is_empty() && src != dst {
                graph.file_imports.entry(src).or_default().insert(dst);
            }
        }
    }
    graph
}

fn build_graph_from_repo_map(doc: &RepoMapDocument) -> DevmapDepGraph {
    let mut graph = DevmapDepGraph {
        available: true,
        warning: Some(
            "DevMap code_graph.json not found; using coarse subsystem neighbors from repo_map.json"
                .into(),
        ),
        ..Default::default()
    };
    for sub in &doc.subsystems {
        let area = sub.area.trim().to_string();
        if area.is_empty() {
            continue;
        }
        let neighbors: HashSet<String> = sub
            .neighbors
            .iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && n != &area)
            .collect();
        graph.subsystem_neighbors.insert(area.clone(), neighbors);
        for file in sub
            .entry_points
            .iter()
            .chain(sub.critical_files.iter())
            .chain(sub.handoff_paths.iter())
            .chain(sub.role_files.values().flatten())
        {
            let norm = normalize_graph_path(file);
            if !norm.is_empty() {
                graph.indexed_files.insert(norm.clone());
                graph.file_to_area.insert(norm, area.clone());
            }
        }
    }
    graph
}

pub(crate) fn load_devmap_dep_graph(repo: &Path) -> DevmapDepGraph {
    let cg_path = code_graph_path(repo);
    if cg_path.is_file() {
        match std::fs::metadata(&cg_path) {
            Ok(meta) if meta.len() > MAX_CODE_GRAPH_BYTES => {
                return DevmapDepGraph {
                    available: false,
                    warning: Some(format!(
                        "DevMap code_graph.json exceeds {} MB cap; dependency ordering degraded",
                        MAX_CODE_GRAPH_BYTES / (1024 * 1024)
                    )),
                    ..Default::default()
                };
            }
            Ok(_) => match std::fs::read(&cg_path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => return parse_code_graph_value(&value),
                    Err(err) => {
                        return DevmapDepGraph {
                            available: false,
                            warning: Some(format!("Could not parse DevMap code_graph.json: {err}")),
                            ..Default::default()
                        };
                    }
                },
                Err(err) => {
                    return DevmapDepGraph {
                        available: false,
                        warning: Some(format!("Could not read DevMap code_graph.json: {err}")),
                        ..Default::default()
                    };
                }
            },
            Err(_) => {}
        }
    }

    let repo_str = repo.to_string_lossy();
    let rm_load = load_repo_map(&repo_str);
    if rm_load.available {
        if let Some(doc) = rm_load.map {
            return build_graph_from_repo_map(&doc);
        }
    }

    DevmapDepGraph {
        available: false,
        warning: Some(
            "DevMap artifacts not found (run `devmap build --manifest` for dependency-aware PR ordering)"
                .into(),
        ),
        ..Default::default()
    }
}

/// Extracts directed PR dependency edges from DevMap.
///
/// If PR B modifies a file `f_b` that imports/depends on file `f_a` modified by
/// PR A (and `f_a != f_b`), then PR A is upstream of PR B (`A -> B`), meaning
/// PR A should land first.
pub(crate) fn extract_devmap_pr_edges(
    candidates: &[OrderCandidate],
    graph: &DevmapDepGraph,
) -> (Vec<PrDependencyEdge>, HashMap<u64, usize>, Vec<String>) {
    let mut unindexed_per_pr: HashMap<u64, usize> = HashMap::new();
    let mut all_unindexed: BTreeSet<String> = BTreeSet::new();
    if !graph.available {
        for c in candidates {
            unindexed_per_pr.insert(c.number, c.changed_files.len());
            for f in &c.changed_files {
                all_unindexed.insert(f.clone());
            }
        }
        return (
            Vec::new(),
            unindexed_per_pr,
            all_unindexed.into_iter().collect(),
        );
    }

    // Build reverse index: file -> PR numbers that modify it.
    let mut file_to_prs: HashMap<String, Vec<u64>> = HashMap::new();
    for c in candidates {
        let mut unindexed = 0usize;
        for f in &c.changed_files {
            let norm = normalize_graph_path(f);
            if !graph.indexed_files.contains(&norm) {
                unindexed += 1;
                all_unindexed.insert(norm.clone());
            }
            file_to_prs.entry(norm).or_default().push(c.number);
        }
        unindexed_per_pr.insert(c.number, unindexed);
    }

    // (upstream_pr, downstream_pr) -> (basis, BTreeSet<evidence>)
    let mut edge_map: BTreeMap<(u64, u64), (&'static str, BTreeSet<String>)> = BTreeMap::new();

    if !graph.file_imports.is_empty() {
        for c in candidates {
            for f in &c.changed_files {
                let src = normalize_graph_path(f);
                if let Some(targets) = graph.file_imports.get(&src) {
                    for dst in targets {
                        if let Some(upstream_prs) = file_to_prs.get(dst) {
                            for &up_pr in upstream_prs {
                                if up_pr != c.number {
                                    let entry = edge_map
                                        .entry((up_pr, c.number))
                                        .or_insert(("file_import", BTreeSet::new()));
                                    if entry.1.len() < 8 {
                                        entry.1.insert(format!("{src} -> {dst}"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    } else if !graph.subsystem_neighbors.is_empty() {
        let mut area_to_prs: HashMap<String, Vec<u64>> = HashMap::new();
        for c in candidates {
            let mut areas = BTreeSet::new();
            for f in &c.changed_files {
                let norm = normalize_graph_path(f);
                if let Some(area) = graph.file_to_area.get(&norm) {
                    areas.insert(area.clone());
                } else if let Some((area, _)) = graph
                    .subsystem_neighbors
                    .iter()
                    .find(|(a, _)| norm.starts_with(&format!("{a}/")) || norm == **a)
                {
                    areas.insert(area.clone());
                }
            }
            for area in areas {
                area_to_prs.entry(area).or_default().push(c.number);
            }
        }
        for (area, downstream_prs) in &area_to_prs {
            if let Some(neighbors) = graph.subsystem_neighbors.get(area) {
                for neighbor in neighbors {
                    if let Some(upstream_prs) = area_to_prs.get(neighbor) {
                        for &up_pr in upstream_prs {
                            for &down_pr in downstream_prs {
                                if up_pr != down_pr {
                                    let entry = edge_map
                                        .entry((up_pr, down_pr))
                                        .or_insert(("subsystem_neighbor", BTreeSet::new()));
                                    if entry.1.len() < 8 {
                                        entry.1.insert(format!("{area} -> {neighbor}"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let edges = edge_map
        .into_iter()
        .map(
            |((upstream_pr, downstream_pr), (basis, evidence))| PrDependencyEdge {
                upstream_pr,
                downstream_pr,
                basis: basis.to_string(),
                evidence: evidence.into_iter().collect(),
            },
        )
        .collect();

    (edges, unindexed_per_pr, all_unindexed.into_iter().collect())
}

/// Deterministic topological ordering via Kahn's algorithm with min-heap
/// tie-breaking by PR number.
///
/// Returns `(ordered_pr_numbers, cycle_groups)` where any PRs remaining with
/// non-zero in-degree after Kahn's pass are flagged as cyclic and appended in
/// ascending PR-number order.
pub(crate) fn compute_topological_order(
    pr_numbers: &[u64],
    edges: &[PrDependencyEdge],
) -> (Vec<u64>, Vec<Vec<u64>>) {
    let mut nodes: BTreeSet<u64> = pr_numbers.iter().copied().collect();
    let mut in_degree: BTreeMap<u64, usize> = nodes.iter().map(|&n| (n, 0)).collect();
    let mut adj: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();

    for edge in edges {
        if nodes.contains(&edge.upstream_pr)
            && nodes.contains(&edge.downstream_pr)
            && edge.upstream_pr != edge.downstream_pr
            && adj
                .entry(edge.upstream_pr)
                .or_default()
                .insert(edge.downstream_pr)
        {
            *in_degree.entry(edge.downstream_pr).or_insert(0) += 1;
        }
    }

    let mut ready: BinaryHeap<Reverse<u64>> = BinaryHeap::new();
    for (&n, &deg) in &in_degree {
        if deg == 0 {
            ready.push(Reverse(n));
        }
    }

    let mut ordered = Vec::with_capacity(nodes.len());
    while let Some(Reverse(u)) = ready.pop() {
        ordered.push(u);
        nodes.remove(&u);
        if let Some(neighbors) = adj.get(&u) {
            for &v in neighbors {
                if let Some(deg) = in_degree.get_mut(&v) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push(Reverse(v));
                    }
                }
            }
        }
    }

    // Any nodes still remaining belong to or depend on a cycle.
    let mut cycles: Vec<Vec<u64>> = Vec::new();
    if !nodes.is_empty() {
        let cycle_nodes: Vec<u64> = nodes.iter().copied().collect();
        cycles.push(cycle_nodes.clone());
        ordered.extend(cycle_nodes);
    }

    (ordered, cycles)
}

/// Runs bounded pairwise quarantined `git merge-tree` checks across `candidates`,
/// reusing cached clean/conflicting pair verdicts from `coordinator` when provided.
pub(crate) fn run_pairwise_pr_merges_cached(
    repo: &Path,
    candidates: &[OrderCandidate],
    max_pairs: usize,
    budget: Duration,
    coordinator: Option<&PrCoordinator>,
) -> (Vec<PrConflictPair>, usize, usize, bool, Option<String>) {
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..candidates.len() {
        for j in (i + 1)..candidates.len() {
            pairs.push((i, j));
        }
    }
    let pairs_total = pairs.len();
    if pairs_total == 0 {
        return (Vec::new(), 0, 0, false, None);
    }

    if let Err(reason) = refuse_partial_clone(repo) {
        let msg = reason.into_message();
        let unknowns = pairs
            .into_iter()
            .take(max_pairs)
            .map(|(i, j)| PrConflictPair {
                pr_a: candidates[i].number,
                pr_b: candidates[j].number,
                state: "unknown".into(),
                paths: Vec::new(),
                paths_total: 0,
                reason: Some(msg.clone()),
            })
            .collect();
        return (unknowns, pairs_total, 0, pairs_total > max_pairs, Some(msg));
    }

    let started = Instant::now();
    let overall = started.checked_add(budget).unwrap_or(started);
    let selected: Vec<(usize, usize)> = pairs.into_iter().take(max_pairs).collect();
    let mut truncated = selected.len() < pairs_total;
    let mut results: Vec<Option<PrConflictPair>> = vec![None; selected.len()];
    let mut pairs_checked = 0usize;
    let mut uncached_indices: Vec<usize> = Vec::new();

    // First pass: satisfy any unchanged pairs directly from the coordinator cache.
    for (slot, &(i, j)) in selected.iter().enumerate() {
        let a = &candidates[i];
        let b = &candidates[j];
        if is_full_oid(&a.head_oid) && is_full_oid(&b.head_oid) {
            if a.head_oid == b.head_oid {
                pairs_checked += 1;
                results[slot] = Some(PrConflictPair {
                    pr_a: a.number,
                    pr_b: b.number,
                    state: "clean".into(),
                    paths: Vec::new(),
                    paths_total: 0,
                    reason: None,
                });
                continue;
            }
            if let Some(coord) = coordinator {
                if let Some(cached) =
                    coord.get_cached_pair(a.number, &a.head_oid, b.number, &b.head_oid)
                {
                    pairs_checked += 1;
                    results[slot] = Some(cached);
                    continue;
                }
            }
        }
        uncached_indices.push(slot);
    }

    if !uncached_indices.is_empty() {
        match ObjectQuarantine::open_stream(repo, overall) {
            Ok(mut stream) => {
                for slot in uncached_indices {
                    let (i, j) = selected[slot];
                    let a = &candidates[i];
                    let b = &candidates[j];
                    if Instant::now() >= overall {
                        truncated = true;
                        results[slot] = Some(PrConflictPair {
                            pr_a: a.number,
                            pr_b: b.number,
                            state: "unknown".into(),
                            paths: Vec::new(),
                            paths_total: 0,
                            reason: Some("Cross-PR merge-tree wall-clock budget exceeded".into()),
                        });
                        continue;
                    }
                    if !is_full_oid(&a.head_oid) || !is_full_oid(&b.head_oid) {
                        results[slot] = Some(PrConflictPair {
                            pr_a: a.number,
                            pr_b: b.number,
                            state: "unknown".into(),
                            paths: Vec::new(),
                            paths_total: 0,
                            reason: Some(
                                "One or both PR head commits were not fetched locally".into(),
                            ),
                        });
                        continue;
                    }
                    let pair_deadline = Instant::now()
                        .checked_add(ORDER_PAIR_BUDGET)
                        .unwrap_or(overall)
                        .min(overall);
                    let verdict =
                        stream.merge_candidate_until(&a.head_oid, &b.head_oid, pair_deadline);
                    pairs_checked += 1;
                    let pair = match verdict {
                        MergeCandidate::Clean { .. } => PrConflictPair {
                            pr_a: a.number,
                            pr_b: b.number,
                            state: "clean".into(),
                            paths: Vec::new(),
                            paths_total: 0,
                            reason: None,
                        },
                        MergeCandidate::Conflict { paths, paths_total } => PrConflictPair {
                            pr_a: a.number,
                            pr_b: b.number,
                            state: "conflict".into(),
                            paths,
                            paths_total,
                            reason: None,
                        },
                        MergeCandidate::Unknown { reason } => PrConflictPair {
                            pr_a: a.number,
                            pr_b: b.number,
                            state: "unknown".into(),
                            paths: Vec::new(),
                            paths_total: 0,
                            reason: Some(reason),
                        },
                    };
                    if let Some(coord) = coordinator {
                        coord.put_cached_pair(a.number, &a.head_oid, b.number, &b.head_oid, &pair);
                    }
                    results[slot] = Some(pair);
                }
            }
            Err(err) => {
                let msg = err.to_string();
                for slot in uncached_indices {
                    let (i, j) = selected[slot];
                    results[slot] = Some(PrConflictPair {
                        pr_a: candidates[i].number,
                        pr_b: candidates[j].number,
                        state: "unknown".into(),
                        paths: Vec::new(),
                        paths_total: 0,
                        reason: Some(msg.clone()),
                    });
                }
                let flattened = results.into_iter().flatten().collect();
                return (flattened, pairs_total, pairs_checked, truncated, Some(msg));
            }
        }
    }

    let flattened = results.into_iter().flatten().collect();
    (flattened, pairs_total, pairs_checked, truncated, None)
}

fn resolve_base_oid_for_order(repo: &Path, base_ref: &str, remote_name: &str) -> Option<String> {
    let base_candidates = [
        format!("refs/remotes/{remote_name}/{base_ref}"),
        format!("refs/heads/{base_ref}"),
        base_ref.to_string(),
    ];
    for cand in &base_candidates {
        if let Ok(oid) = git_text(
            repo,
            &["rev-parse", "--verify", &format!("{cand}^{{commit}}")],
        ) {
            let trimmed = oid.trim();
            if is_full_oid(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn commit_exists_locally(repo: &Path, oid: &str) -> bool {
    is_full_oid(oid)
        && git_captured(repo, &["cat-file", "-e", &format!("{oid}^{{commit}}")])
            .map(|r| r.success)
            .unwrap_or(false)
}

fn devmap_mtime_signature(repo: &Path) -> String {
    let cg_path = code_graph_path(repo);
    let cg_sig = std::fs::metadata(&cg_path)
        .ok()
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}:{}", mtime, m.len())
        })
        .unwrap_or_else(|| "missing".to_string());
    let rm_path = repo.join(".devcouncil/repo_map.json");
    let rm_sig = std::fs::metadata(&rm_path)
        .ok()
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}:{}", mtime, m.len())
        })
        .unwrap_or_else(|| "missing".to_string());
    format!("cg={cg_sig}|rm={rm_sig}")
}

fn build_order_snapshot_key(
    repo: &Path,
    prs: &[GhOrderPr],
    base_oids: &HashMap<String, String>,
    prs_total: usize,
    prs_truncated: bool,
) -> String {
    let mut hasher = Sha256::new();
    let canonical = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update(b"|");
    hasher.update(devmap_mtime_signature(repo).as_bytes());
    hasher.update(format!("|total={prs_total}|trunc={prs_truncated}|").as_bytes());

    let mut entries: Vec<(u64, &str, &str, &str)> = prs
        .iter()
        .map(|pr| {
            let base_oid = base_oids
                .get(&pr.base_ref_name)
                .map(String::as_str)
                .unwrap_or("");
            (
                pr.number,
                pr.head_ref_oid.as_str(),
                pr.base_ref_name.as_str(),
                base_oid,
            )
        })
        .collect();
    entries.sort_by_key(|(num, _, _, _)| *num);
    for (num, head_oid, base_ref, base_oid) in entries {
        hasher.update(format!("{num}:{head_oid}:{base_ref}:{base_oid};").as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn changed_files_for_pr_with_base(
    repo: &Path,
    base_oid: Option<&str>,
    head_oid: &str,
) -> Vec<String> {
    if !is_full_oid(head_oid) {
        return Vec::new();
    }
    let Some(base_oid) = base_oid.filter(|s| is_full_oid(s)) else {
        return Vec::new();
    };
    let merge_base = git_text(repo, &["merge-base", base_oid, head_oid])
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| is_full_oid(s))
        .unwrap_or_else(|| base_oid.to_string());
    let range = format!("{merge_base}..{head_oid}");
    git_text(
        repo,
        &["diff-tree", "-r", "--no-commit-id", "--name-only", &range],
    )
    .map(|out| {
        out.lines()
            .map(normalize_graph_path)
            .filter(|l| !l.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

/// Core ordering pipeline operating on already-resolved candidates. Separated
/// from `gh` listing/fetching so unit tests can exercise conflict detection,
/// DevMap edges, cycles, and truncation directly on local git repositories.
#[cfg(test)]
pub(crate) fn compute_pr_order_report(
    repo: &Path,
    candidates: Vec<OrderCandidate>,
    prs_total: usize,
    prs_truncated: bool,
    max_pairs: usize,
    budget: Duration,
) -> PrOrderReport {
    compute_pr_order_report_with_coordinator(
        repo,
        candidates,
        prs_total,
        prs_truncated,
        max_pairs,
        budget,
        None,
    )
}

pub(crate) fn compute_pr_order_report_with_coordinator(
    repo: &Path,
    candidates: Vec<OrderCandidate>,
    prs_total: usize,
    prs_truncated: bool,
    max_pairs: usize,
    budget: Duration,
    coordinator: Option<&PrCoordinator>,
) -> PrOrderReport {
    let mut warnings: Vec<String> = Vec::new();
    if prs_truncated {
        warnings.push(format!(
            "Open pull request count ({prs_total}) exceeded cap ({MAX_ORDER_PRS}); ordering is truncated"
        ));
    }

    let (conflicts, pairs_total, pairs_checked, pairs_truncated, merge_warning) =
        run_pairwise_pr_merges_cached(repo, &candidates, max_pairs, budget, coordinator);
    if let Some(w) = merge_warning {
        warnings.push(w);
    }
    if pairs_truncated {
        warnings.push(format!(
            "Pairwise conflict check truncated ({pairs_checked}/{pairs_total} pairs checked, cap {max_pairs})"
        ));
    }

    let devmap_graph = load_devmap_dep_graph(repo);
    let devmap_available = devmap_graph.available;
    if let Some(ref w) = devmap_graph.warning {
        warnings.push(w.clone());
    }

    let (dependencies, unindexed_per_pr, unindexed_files) =
        extract_devmap_pr_edges(&candidates, &devmap_graph);
    if devmap_available && !unindexed_files.is_empty() {
        warnings.push(format!(
            "{} changed file(s) are not indexed in DevMap; dependency edges may be incomplete",
            unindexed_files.len()
        ));
    }

    let pr_numbers: Vec<u64> = candidates.iter().map(|c| c.number).collect();
    let (ordered_numbers, cycles) = compute_topological_order(&pr_numbers, &dependencies);
    if !cycles.is_empty() {
        warnings.push(format!(
            "Dependency cycle detected among PRs: {}",
            cycles
                .iter()
                .flatten()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let cycle_set: HashSet<u64> = cycles.iter().flatten().copied().collect();
    let mut depends_on_map: HashMap<u64, BTreeSet<u64>> = HashMap::new();
    for edge in &dependencies {
        depends_on_map
            .entry(edge.downstream_pr)
            .or_default()
            .insert(edge.upstream_pr);
    }
    let mut conflicts_map: HashMap<u64, BTreeSet<u64>> = HashMap::new();
    for pair in &conflicts {
        if pair.state == "conflict" {
            conflicts_map
                .entry(pair.pr_a)
                .or_default()
                .insert(pair.pr_b);
            conflicts_map
                .entry(pair.pr_b)
                .or_default()
                .insert(pair.pr_a);
        }
    }

    let by_number: HashMap<u64, &OrderCandidate> =
        candidates.iter().map(|c| (c.number, c)).collect();
    let mut order = Vec::with_capacity(ordered_numbers.len());
    for (idx, num) in ordered_numbers.into_iter().enumerate() {
        if let Some(c) = by_number.get(&num) {
            if let Some(ref err) = c.fetch_error {
                warnings.push(format!("PR #{num} fetch warning: {err}"));
            }
            order.push(PrOrderEntry {
                number: c.number,
                title: c.title.clone(),
                head_ref: c.head_ref.clone(),
                base_ref: c.base_ref.clone(),
                head_oid: c.head_oid.clone(),
                url: c.url.clone(),
                is_draft: c.is_draft,
                rank: idx + 1,
                depends_on: depends_on_map
                    .get(&num)
                    .map(|s| s.iter().copied().collect())
                    .unwrap_or_default(),
                conflicts_with: conflicts_map
                    .get(&num)
                    .map(|s| s.iter().copied().collect())
                    .unwrap_or_default(),
                changed_files_count: c.changed_files.len(),
                unindexed_files_count: unindexed_per_pr.get(&num).copied().unwrap_or(0),
                in_cycle: cycle_set.contains(&num),
                fetch_error: c.fetch_error.clone(),
            });
        }
    }

    let truncated = prs_truncated || pairs_truncated;
    PrOrderReport {
        ok: !truncated,
        available: true,
        error: None,
        prs_total,
        prs_analyzed: candidates.len(),
        pairs_total,
        pairs_checked,
        truncated,
        devmap_available,
        order,
        conflicts,
        dependencies,
        cycles,
        unindexed_files,
        warnings,
        from_cache: false,
        dry_run_plan: None,
        plan_hash: None,
    }
}

/// Core cached ordering pipeline for a fetched list of open PRs.
///
/// Separated from `gh pr list` so unit tests can exercise snapshot cache hits,
/// zero-fetch guarantees, incremental pairwise reuse, and invalidation on
/// `head_oid`, `base_oid`, or DevMap `code_graph.json` mtime changes.
fn order_prs_with_coordinator<F>(
    repo: &Path,
    remote_name: &str,
    prs: Vec<GhOrderPr>,
    prs_total: usize,
    prs_truncated: bool,
    coordinator: &PrCoordinator,
    mut fetch_pr_head: F,
) -> PrOrderReport
where
    F: FnMut(&mut StagingRefSet, &str, u64) -> Result<String, String>,
{
    let mut base_oids: HashMap<String, String> = HashMap::new();
    for pr in &prs {
        if !base_oids.contains_key(&pr.base_ref_name) {
            if let Some(oid) = resolve_base_oid_for_order(repo, &pr.base_ref_name, remote_name) {
                base_oids.insert(pr.base_ref_name.clone(), oid);
            }
        }
    }

    let snapshot_key = build_order_snapshot_key(repo, &prs, &base_oids, prs_total, prs_truncated);
    if let Some(cached) = coordinator.get_order_snapshot(&snapshot_key) {
        return cached;
    }

    let mut staging = StagingRefSet::new(repo.to_path_buf());
    let mut candidates = Vec::with_capacity(prs.len());

    for pr in prs {
        let mut head_oid = pr.head_ref_oid.clone();
        let mut fetch_error = None;
        let base_oid = base_oids.get(&pr.base_ref_name).map(String::as_str);

        // Skip network ref fetch when the exact head_oid already exists locally.
        if !commit_exists_locally(repo, &head_oid) {
            match fetch_pr_head(&mut staging, remote_name, pr.number) {
                Ok(fetched_oid) => {
                    head_oid = fetched_oid;
                }
                Err(err) => {
                    head_oid.clear();
                    fetch_error = Some(err);
                }
            }
        }

        let changed_files = if let Some(b_oid) = base_oid {
            if let Some(cached_files) = coordinator.get_cached_pr_files(pr.number, &head_oid, b_oid)
            {
                cached_files
            } else {
                let computed = changed_files_for_pr_with_base(repo, Some(b_oid), &head_oid);
                coordinator.put_cached_pr_files(pr.number, &head_oid, b_oid, &computed);
                computed
            }
        } else {
            Vec::new()
        };

        candidates.push(OrderCandidate {
            number: pr.number,
            title: sanitize_gh_title(&pr.title),
            head_ref: pr.head_ref_name,
            base_ref: pr.base_ref_name,
            head_oid,
            url: pr.url,
            is_draft: pr.is_draft,
            changed_files,
            fetch_error,
        });
    }

    let report = compute_pr_order_report_with_coordinator(
        repo,
        candidates,
        prs_total,
        prs_truncated,
        MAX_MERGE_PAIRS,
        ORDER_TOTAL_BUDGET,
        Some(coordinator),
    );

    // Explicitly drop staging refs before returning so cleanup is guaranteed.
    drop(staging);

    // Only cache complete, available snapshots without transient fetch errors.
    if report.available && report.order.iter().all(|e| e.fetch_error.is_none()) {
        coordinator.put_order_snapshot(snapshot_key, &report);
    }

    report
}

/// Syncs local PR refs via [`sync_pr_refs`] and attaches a hash-pinned
/// [`PrDryRunPlan`] to `report` within `budget`.
///
/// Degrades gracefully by appending a warning if `budget` is already exhausted
/// or if local dry-run planning returns an error.
pub fn attach_dry_run_plan(
    repo: &Path,
    report: &mut PrOrderReport,
    remote_name: Option<&str>,
    pr_numbers: &[u64],
    offline_sync: bool,
    budget: Duration,
) {
    if budget.is_zero() {
        report
            .warnings
            .push("Dry-run plan skipped: ORDER_TOTAL_BUDGET exceeded".to_string());
        return;
    }

    let started = Instant::now();
    let repo_str = repo.to_string_lossy().to_string();
    match sync_pr_refs(&PrSyncRequest {
        repo_path: repo_str.clone(),
        remote: remote_name.map(str::to_string),
        pr_numbers: pr_numbers.to_vec(),
        offline: offline_sync,
    }) {
        Ok(sync_res) => {
            report.warnings.extend(sync_res.warnings);
        }
        Err(err) => {
            report
                .warnings
                .push(format!("Local PR ref sync failed: {}", err.into_message()));
            return;
        }
    }

    let remaining = budget.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        report.warnings.push(
            "Dry-run plan skipped: ORDER_TOTAL_BUDGET exceeded after PR ref sync".to_string(),
        );
        return;
    }

    let base_refs: BTreeSet<&str> = report
        .order
        .iter()
        .map(|entry| entry.base_ref.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let base_ref = if base_refs.len() == 1 {
        base_refs.into_iter().next().map(str::to_string)
    } else {
        None
    };

    match plan_dry_run_within(
        &PrPlanRequest {
            repo_path: repo_str,
            base_ref,
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
        },
        remaining,
    ) {
        Ok(plan) => {
            report.plan_hash = Some(plan.plan_hash.clone());
            report.dry_run_plan = Some(plan);
        }
        Err(err) => {
            report
                .warnings
                .push(format!("Dry-run plan unavailable: {}", err.into_message()));
        }
    }
}

/// Computes cross-PR conflicts and DevMap-grounded topological merge order for
/// open pull requests in `repo_path`, backed by the shared [`PrCoordinator`] cache.
pub fn order_pull_requests(
    repo_path: &str,
    pr_numbers: Option<&[u64]>,
) -> Result<PrOrderReport, CommandError> {
    order_pull_requests_with_options(repo_path, pr_numbers, false)
}

/// [`order_pull_requests`] with an opt-in `include_dry_run_plan` flag that syncs
/// local PR refs via [`sync_pr_refs`] and attaches a hash-pinned [`PrDryRunPlan`]
/// bounded by the remaining [`ORDER_TOTAL_BUDGET`].
pub fn order_pull_requests_with_options(
    repo_path: &str,
    pr_numbers: Option<&[u64]>,
    include_dry_run_plan: bool,
) -> Result<PrOrderReport, CommandError> {
    let started = Instant::now();
    let repo = validate_repo_git_safe(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Ok(PrOrderReport::unavailable(reason));
    }
    let remote = match discover_github_remote(repo_path)? {
        Some(r) => r,
        None => return Ok(PrOrderReport::unavailable("No GitHub remote configured")),
    };
    let remote_v = git_text(&repo, &["remote", "-v"]).unwrap_or_default();
    let remote_name = pick_named_github_remote(&remote_v)
        .map(|r| r.name)
        .unwrap_or_else(|| "origin".to_string());

    let fetch_limit = (MAX_ORDER_PRS + 1).to_string();
    let stdout = match run_gh(
        &remote,
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            &fetch_limit,
            "--json",
            "number,title,headRefName,baseRefName,headRefOid,isDraft,url",
        ],
        Duration::from_secs(45),
        Some(&repo),
    ) {
        Ok(out) => out,
        Err(err) => return Ok(PrOrderReport::unavailable(err.into_message())),
    };

    let mut prs: Vec<GhOrderPr> = match serde_json::from_slice(&stdout) {
        Ok(parsed) => parsed,
        Err(err) => {
            return Ok(PrOrderReport::unavailable(format!(
                "Could not parse gh pr list output: {err}"
            )));
        }
    };

    if let Some(filter) = pr_numbers {
        if !filter.is_empty() {
            let allowed: HashSet<u64> = filter.iter().copied().collect();
            prs.retain(|pr| allowed.contains(&pr.number));
        }
    }

    let prs_total = prs.len();
    let prs_truncated = prs.len() > MAX_ORDER_PRS;
    prs.truncate(MAX_ORDER_PRS);

    let coordinator = PrCoordinator::for_repo(repo_path);
    let mut report = order_prs_with_coordinator(
        &repo,
        &remote_name,
        prs,
        prs_total,
        prs_truncated,
        &coordinator,
        |staging, rname, num| staging.fetch_pr_head(rname, num),
    );
    if include_dry_run_plan && report.available {
        let analyzed_numbers: Vec<u64> = report.order.iter().map(|entry| entry.number).collect();
        let remaining = ORDER_TOTAL_BUDGET.saturating_sub(started.elapsed());
        attach_dry_run_plan(
            &repo,
            &mut report,
            Some(&remote_name),
            &analyzed_numbers,
            false,
            remaining,
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};
    use serde_json::json;
    use std::fs;

    fn make_commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
        if let Some(parent) = dir.join(file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dir.join(file), content).unwrap();
        git_in(dir, &["add", file]);
        git_in(dir, &["commit", "-m", msg]);
        git_text(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn staging_ref_set_cleans_up_refs_on_drop() {
        let dir = git_repo();
        let root = dir.path();
        let oid = make_commit(root, "a.txt", "1\n", "init");

        let created_ref = {
            let mut set = StagingRefSet::new(root.to_path_buf());
            let r = set.create_local_ref_for_test(42, &oid).unwrap();
            assert!(git_text(root, &["rev-parse", "--verify", &r]).is_ok());
            r
        };

        assert!(
            git_text(root, &["rev-parse", "--verify", &created_ref]).is_err(),
            "staging ref {created_ref} must be deleted on drop"
        );
    }

    #[test]
    fn cross_pr_conflict_detection_and_devmap_topological_ordering() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "src/core.rs", "pub fn core() {}\n", "base core");
        make_commit(root, "src/app.rs", "pub fn app() {}\n", "base app");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // PR #10 modifies src/app.rs (downstream)
        git_in(root, &["checkout", "-b", "pr-10", &base_branch]);
        let oid_10 = make_commit(root, "src/app.rs", "pub fn app() { /* pr10 */ }\n", "pr10");

        // PR #20 modifies src/core.rs (upstream)
        git_in(root, &["checkout", "-b", "pr-20", &base_branch]);
        let oid_20 = make_commit(
            root,
            "src/core.rs",
            "pub fn core() { /* pr20 */ }\n",
            "pr20",
        );

        // PR #30 conflicts with PR #10 on src/app.rs
        git_in(root, &["checkout", "-b", "pr-30", &base_branch]);
        let oid_30 = make_commit(root, "src/app.rs", "pub fn app() { /* pr30 */ }\n", "pr30");

        // Write a DevMap code_graph.json where src/app.rs imports src/core.rs
        let cg_path = root.join(".devcouncil/graph/code_graph.json");
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_string(&json!({
                "nodes": [
                    { "id": "src/core.rs", "path": "src/core.rs", "kind": "file" },
                    { "id": "src/app.rs", "path": "src/app.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/app.rs", "target": "src/core.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let candidates = vec![
            OrderCandidate {
                number: 10,
                title: "App change".into(),
                head_ref: "pr-10".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_10,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["src/app.rs".into()],
                fetch_error: None,
            },
            OrderCandidate {
                number: 20,
                title: "Core change".into(),
                head_ref: "pr-20".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_20,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["src/core.rs".into()],
                fetch_error: None,
            },
            OrderCandidate {
                number: 30,
                title: "Conflicting app change".into(),
                head_ref: "pr-30".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_30,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["src/app.rs".into(), "src/unindexed.rs".into()],
                fetch_error: None,
            },
        ];

        let report = compute_pr_order_report(
            root,
            candidates,
            3,
            false,
            MAX_MERGE_PAIRS,
            ORDER_TOTAL_BUDGET,
        );

        assert!(report.ok);
        assert!(report.devmap_available);
        assert!(report.cycles.is_empty());

        // PR #20 (core.rs) must be ranked first because #10 and #30 import core.rs.
        let ordered_nums: Vec<u64> = report.order.iter().map(|e| e.number).collect();
        assert_eq!(ordered_nums, vec![20, 10, 30]);

        // Pair (#10, #30) must conflict on src/app.rs.
        let conflict = report
            .conflicts
            .iter()
            .find(|p| (p.pr_a == 10 && p.pr_b == 30) || (p.pr_a == 30 && p.pr_b == 10))
            .expect("pair 10-30");
        assert_eq!(conflict.state, "conflict");
        assert!(conflict.paths.iter().any(|p| p == "src/app.rs"));

        // Unindexed file reported honestly.
        assert!(report
            .unindexed_files
            .iter()
            .any(|f| f == "src/unindexed.rs"));
        assert!(report.warnings.iter().any(|w| w.contains("not indexed")));
    }

    #[test]
    fn topological_order_flags_dependency_cycles_deterministically() {
        let edges = vec![
            PrDependencyEdge {
                upstream_pr: 1,
                downstream_pr: 2,
                basis: "file_import".into(),
                evidence: vec!["b.rs -> a.rs".into()],
            },
            PrDependencyEdge {
                upstream_pr: 2,
                downstream_pr: 1,
                basis: "file_import".into(),
                evidence: vec!["a.rs -> b.rs".into()],
            },
            PrDependencyEdge {
                upstream_pr: 3,
                downstream_pr: 4,
                basis: "file_import".into(),
                evidence: vec!["d.rs -> c.rs".into()],
            },
        ];

        let (order, cycles) = compute_topological_order(&[4, 2, 3, 1], &edges);
        // Acyclic #3 -> #4 come first, then cyclic #1, #2 in deterministic ascending order.
        assert_eq!(order, vec![3, 4, 1, 2]);
        assert_eq!(cycles, vec![vec![1, 2]]);
    }

    #[test]
    fn pairwise_merges_report_truncated_when_exceeding_pair_cap() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "base.txt", "0\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let mut candidates = Vec::new();
        for n in 1..=4u64 {
            git_in(root, &["checkout", "-b", &format!("pr-{n}"), &base_branch]);
            let oid = make_commit(root, &format!("f{n}.txt"), "x\n", &format!("pr{n}"));
            candidates.push(OrderCandidate {
                number: n,
                title: format!("PR {n}"),
                head_ref: format!("pr-{n}"),
                base_ref: base_branch.clone(),
                head_oid: oid,
                url: String::new(),
                is_draft: false,
                changed_files: vec![format!("f{n}.txt")],
                fetch_error: None,
            });
        }

        // 4 PRs = 6 pairs; cap at 2 pairs.
        let report = compute_pr_order_report(root, candidates, 4, false, 2, ORDER_TOTAL_BUDGET);
        assert!(report.truncated);
        assert!(!report.ok);
        assert_eq!(report.pairs_total, 6);
        assert_eq!(report.pairs_checked, 2);
    }

    #[test]
    fn order_cache_hits_with_zero_fetches_and_invalidates_on_head_base_or_code_graph_change() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "base.txt", "v1\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/a", &base_branch]);
        let oid_a = make_commit(root, "a.txt", "a\n", "pr a");

        git_in(root, &["checkout", "-b", "feat/b", &base_branch]);
        let oid_b = make_commit(root, "b.txt", "b\n", "pr b");

        let cache_dir = tempfile::tempdir().unwrap();
        let coord = PrCoordinator::with_cache_dir(
            root.to_path_buf(),
            cache_dir.path().to_path_buf(),
            10 * 1024 * 1024,
        );

        let prs = vec![
            GhOrderPr {
                number: 10,
                title: "PR A".into(),
                head_ref_name: "feat/a".into(),
                base_ref_name: base_branch.clone(),
                head_ref_oid: oid_a.clone(),
                is_draft: false,
                url: "https://github.com/o/r/pull/10".into(),
            },
            GhOrderPr {
                number: 11,
                title: "PR B".into(),
                head_ref_name: "feat/b".into(),
                base_ref_name: base_branch.clone(),
                head_ref_oid: oid_b.clone(),
                is_draft: false,
                url: "https://github.com/o/r/pull/11".into(),
            },
        ];

        // First call computes and caches the report.
        let mut fetches_1 = 0usize;
        let r1 = order_prs_with_coordinator(
            root,
            "origin",
            prs.clone(),
            2,
            false,
            &coord,
            |_staging, _rname, _num| {
                fetches_1 += 1;
                Err("unexpected network fetch".into())
            },
        );
        assert!(!r1.from_cache);
        assert_eq!(r1.order.len(), 2);
        assert_eq!(fetches_1, 0);

        // Second call with unchanged heads and code_graph.json hits cache with zero fetches.
        let mut fetches_2 = 0usize;
        let r2 = order_prs_with_coordinator(
            root,
            "origin",
            prs.clone(),
            2,
            false,
            &coord,
            |_staging, _rname, _num| {
                fetches_2 += 1;
                Err("unexpected network fetch".into())
            },
        );
        assert!(r2.from_cache, "second call must serve from cache");
        assert_eq!(fetches_2, 0);
        assert_eq!(r2.order, r1.order);

        // Modifying DevMap code_graph.json invalidates the cached snapshot immediately.
        let cg = code_graph_path(root);
        if let Some(parent) = cg.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(
            &cg,
            serde_json::to_vec(&json!({ "nodes": [], "edges": [] })).unwrap(),
        )
        .unwrap();
        let r3 = order_prs_with_coordinator(
            root,
            "origin",
            prs.clone(),
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(
            !r3.from_cache,
            "modifying code_graph.json must invalidate order snapshot cache"
        );

        // Advancing base branch invalidates the cached snapshot immediately.
        git_in(root, &["checkout", &base_branch]);
        make_commit(root, "base2.txt", "v2\n", "base advance");
        let r4 = order_prs_with_coordinator(
            root,
            "origin",
            prs,
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(
            !r4.from_cache,
            "advancing base_oid must invalidate order snapshot cache"
        );
    }

    #[test]
    fn pr_order_default_omits_dry_run_plan_and_opt_in_attaches_deterministic_plan_hash() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "base.txt", "0\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "pr-10", &base_branch]);
        let oid_10 = make_commit(root, "a.txt", "from pr 10\n", "pr 10");
        git_in(root, &["update-ref", "refs/waylode/pr/10/head", &oid_10]);

        git_in(root, &["checkout", "-b", "pr-11", &base_branch]);
        let oid_11 = make_commit(root, "b.txt", "from pr 11\n", "pr 11");
        git_in(root, &["update-ref", "refs/waylode/pr/11/head", &oid_11]);

        git_in(root, &["checkout", &base_branch]);

        let candidates = vec![
            OrderCandidate {
                number: 10,
                title: "PR 10".into(),
                head_ref: "pr-10".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_10,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["a.txt".into()],
                fetch_error: None,
            },
            OrderCandidate {
                number: 11,
                title: "PR 11".into(),
                head_ref: "pr-11".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_11,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["b.txt".into()],
                fetch_error: None,
            },
        ];

        // Default output omits dry_run_plan and plan_hash.
        let mut report =
            compute_pr_order_report(root, candidates.clone(), 2, false, 8, ORDER_TOTAL_BUDGET);
        assert!(report.dry_run_plan.is_none());
        assert!(report.plan_hash.is_none());

        // Opt-in attaches a deterministic PrDryRunPlan with matching plan_hash.
        attach_dry_run_plan(root, &mut report, None, &[10, 11], true, ORDER_TOTAL_BUDGET);
        let plan_a = report
            .dry_run_plan
            .clone()
            .expect("dry_run_plan attached when enabled");
        assert_eq!(report.plan_hash.as_deref(), Some(plan_a.plan_hash.as_str()));
        assert_eq!(plan_a.plan_hash.len(), 64);
        assert_eq!(plan_a.ready_to_merge, 2);

        let mut report2 =
            compute_pr_order_report(root, candidates.clone(), 2, false, 8, ORDER_TOTAL_BUDGET);
        attach_dry_run_plan(
            root,
            &mut report2,
            None,
            &[10, 11],
            true,
            ORDER_TOTAL_BUDGET,
        );
        assert_eq!(report2.plan_hash, report.plan_hash);

        // Zero remaining budget degrades cleanly with a warning and no plan.
        let mut exhausted =
            compute_pr_order_report(root, candidates, 2, false, 8, ORDER_TOTAL_BUDGET);
        attach_dry_run_plan(root, &mut exhausted, None, &[10, 11], true, Duration::ZERO);
        assert!(exhausted.dry_run_plan.is_none());
        assert!(exhausted.plan_hash.is_none());
        assert!(exhausted
            .warnings
            .iter()
            .any(|w| w.contains("ORDER_TOTAL_BUDGET")));
    }
}
