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
//! 4. Queries the live DevMap SQLite store and CSR sidecar read-only via
//!    [`devmap_query::plan_merge_queue`] (falling back to static
//!    `code_graph.json` file imports and non-cyclic `repo_map.json` subsystem
//!    advisories when the live store or CSR sidecar is absent or unverified) to
//!    produce a deterministic topological merge order, reporting dependency
//!    cycles and unindexed files honestly as warnings.

use super::pr_coordinator::PrCoordinator;
use super::{
    find_named_github_remote, gh_unavailable_reason, probe_gh_cli, run_gh, sanitize_gh_title,
};
use crate::devmap::repo_map::{load_repo_map, repo_map_path, RepoMapDocument};
use crate::devmap::viz::code_graph_path;
use crate::engine::git_cli::{git_captured, git_text, git_text_network};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeCandidate, ObjectQuarantine, QuarantineError,
};
use crate::engine::process::is_deferred_under_load;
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

/// Hard cap on the number of open pull requests analyzed in one interactive ordering call.
pub const MAX_ORDER_PRS: usize = 32;

/// Higher analysis cap used for repo-level orchestration plans (`plan_dry_run`).
pub const MAX_ORCHESTRATION_ORDER_PRS: usize = 128;

/// Maximum DevMap artifact size hashed for content fingerprinting (8 MiB).
const MAX_DEVMAP_FINGERPRINT_HASH_BYTES: u64 = 8 * 1024 * 1024;

/// Unified pull request metadata accepted by [`PrCoordinator`] from either
/// live GitHub API responses or locally synced `refs/waylode/pr/*` refs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrSnapshotEntry {
    pub number: u64,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    /// Optional pre-resolved base commit SHA; resolved locally when `None`.
    pub base_oid: Option<String>,
    pub url: String,
    pub is_draft: bool,
}

/// Configuration for [`PrCoordinator`] PR ordering snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrSnapshotOptions {
    /// Maximum number of open pull requests to analyze in this snapshot.
    pub max_prs: usize,
    /// Maximum number of pairwise quarantined merge checks to run.
    pub max_pairs: usize,
    /// Wall-clock budget for pairwise quarantined merge checks.
    pub budget: Duration,
}

/// How many open pull requests the listing reported, and whether it was cut
/// to a cap before ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListedPrs {
    /// Open pull request count before any cap was applied.
    pub total: usize,
    /// Whether the listing was truncated to a cap.
    pub truncated: bool,
}

impl Default for PrSnapshotOptions {
    fn default() -> Self {
        Self {
            max_prs: MAX_ORDER_PRS,
            max_pairs: MAX_MERGE_PAIRS,
            budget: ORDER_TOTAL_BUDGET,
        }
    }
}

impl PrSnapshotOptions {
    /// Snapshot options tailored for orchestration dry-run planning, using
    /// [`MAX_ORCHESTRATION_ORDER_PRS`] and the caller's wall-clock budget.
    pub fn for_orchestration(budget: Duration) -> Self {
        Self {
            max_prs: MAX_ORCHESTRATION_ORDER_PRS,
            max_pairs: MAX_MERGE_PAIRS,
            budget,
        }
    }
}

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
    /// `symbol_call` | `file_import` | `subsystem_neighbor`.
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
}

impl PrOrderReport {
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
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
    pub base_oid: Option<String>,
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

/// Extracts directed PR dependency edges from static DevMap JSON artifacts.
///
/// If PR B modifies a file `f_b` that imports/depends on file `f_a` modified by
/// PR A (and `f_a != f_b`), then PR A is upstream of PR B (`A -> B`), meaning
/// PR A should land first.
///
/// When falling back to `repo_map.json`, symmetric `subsystem_neighbors` pairs
/// are emitted as non-cyclic advisory warnings instead of bidirectional edges
/// so cross-subsystem PR pairs do not trigger false cycles.
pub(crate) fn extract_devmap_pr_edges(
    candidates: &[OrderCandidate],
    graph: &DevmapDepGraph,
) -> (
    Vec<PrDependencyEdge>,
    HashMap<u64, usize>,
    Vec<String>,
    Vec<String>,
) {
    let mut unindexed_per_pr: HashMap<u64, usize> = HashMap::new();
    let mut all_unindexed: BTreeSet<String> = BTreeSet::new();
    let mut advisory_warnings: Vec<String> = Vec::new();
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
            advisory_warnings,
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
        let mut symmetric_advisories: BTreeMap<(u64, u64), BTreeSet<(String, String)>> =
            BTreeMap::new();
        for (area, downstream_prs) in &area_to_prs {
            if let Some(neighbors) = graph.subsystem_neighbors.get(area) {
                for neighbor in neighbors {
                    let is_symmetric = graph
                        .subsystem_neighbors
                        .get(neighbor)
                        .is_some_and(|rev| rev.contains(area));
                    if let Some(upstream_prs) = area_to_prs.get(neighbor) {
                        for &up_pr in upstream_prs {
                            for &down_pr in downstream_prs {
                                if up_pr != down_pr {
                                    if is_symmetric {
                                        let pr_pair = (up_pr.min(down_pr), up_pr.max(down_pr));
                                        let area_pair = if area <= neighbor {
                                            (area.clone(), neighbor.clone())
                                        } else {
                                            (neighbor.clone(), area.clone())
                                        };
                                        symmetric_advisories
                                            .entry(pr_pair)
                                            .or_default()
                                            .insert(area_pair);
                                    } else {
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
        for ((pr_a, pr_b), pairs) in symmetric_advisories {
            let desc: Vec<String> = pairs
                .into_iter()
                .take(4)
                .map(|(a, b)| format!("{a} <-> {b}"))
                .collect();
            advisory_warnings.push(format!(
                "Advisory: PR #{pr_a} and PR #{pr_b} touch symmetric repo_map.json neighbor subsystems ({}); omitting bidirectional edge to avoid false cycles",
                desc.join(", ")
            ));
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

    (
        edges,
        unindexed_per_pr,
        all_unindexed.into_iter().collect(),
        advisory_warnings,
    )
}

struct LiveDevmapExtraction {
    dependencies: Vec<PrDependencyEdge>,
    unindexed_per_pr: HashMap<u64, usize>,
    unindexed_files: Vec<String>,
    warnings: Vec<String>,
}

enum LiveDevmapOutcome {
    Used(LiveDevmapExtraction),
    Absent,
    Degraded(String),
}

/// What `devmap-query` says of a plan whose only shortcoming is that it was built
/// without its `parse` feature.
const PARSE_FREE_REASON: &str = "without `parse` feature";

/// Said of every order that rests on such a plan.
const UNPARSED_PLAN_WARNING: &str =
    "The order uses the calls in the DevMap index; the pull requests' own code was not parsed, so calls they add or remove are not counted";

/// Returns `true` when `plan_merge_queue` verified the base commit and queried
/// the live CSR sidecar for at least one target.
///
/// Waylode links `devmap-query` without the `parse` feature, so
/// `plan_merge_queue` marks `verified = false` with an explicit `"without
/// `parse` feature"` reason even after verifying the CSR graph and base SHA
/// and computing symbol-level `conflict_matrix` / `advisory_links`. Any real
/// verification failure (missing CSR, stale base SHA, dirty-node error) sets
/// `csr_graph_available = false` or `targets_analyzed = 0`.
///
/// An accepted plan with `verified = false` is reported as [`UNPARSED_PLAN_WARNING`].
fn is_live_merge_queue_plan_usable(report: &devmap_query::MergeQueuePlanReport) -> bool {
    report.csr_graph_available
        && report.targets_analyzed > 0
        && report.index_state == devmap_query::model::IndexState::Ready
        && (report.verified
            || report
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains(PARSE_FREE_REASON)))
}

fn format_symbol_link_evidence(link: &devmap_query::SemanticSymbolLink) -> String {
    format!(
        "{} ({}) -> {} ({})",
        link.caller_symbol, link.caller_file, link.callee_symbol, link.callee_file
    )
}

fn collect_merge_queue_edges(
    report: &devmap_query::MergeQueuePlanReport,
    oid_to_prs: &HashMap<String, Vec<u64>>,
    oid_to_files: &HashMap<String, HashSet<String>>,
    edge_map: &mut BTreeMap<(u64, u64), (&'static str, BTreeSet<String>)>,
) {
    let mut insert_directed = |upstream_prs: &[u64],
                               downstream_prs: &[u64],
                               evidence_items: &[String],
                               fallback: &str| {
        for &up_pr in upstream_prs {
            for &down_pr in downstream_prs {
                if up_pr == down_pr {
                    continue;
                }
                let entry = edge_map
                    .entry((up_pr, down_pr))
                    .or_insert(("symbol_call", BTreeSet::new()));
                if evidence_items.is_empty() {
                    if entry.1.len() < 8 {
                        entry.1.insert(fallback.to_string());
                    }
                } else {
                    for ev in evidence_items {
                        if entry.1.len() >= 8 {
                            break;
                        }
                        entry.1.insert(ev.clone());
                    }
                }
            }
        }
    };

    for edge in report
        .conflict_matrix
        .iter()
        .chain(report.advisory_links.iter())
    {
        let Some(prs_a) = oid_to_prs.get(&edge.target_a) else {
            continue;
        };
        let Some(prs_b) = oid_to_prs.get(&edge.target_b) else {
            continue;
        };
        let all_evidence: Vec<String> = edge
            .caller_callee_edges
            .iter()
            .map(format_symbol_link_evidence)
            .collect();

        match edge.dependency_direction.as_deref() {
            Some("a_calls_b") => {
                // target_a calls target_b => callee (b) lands before caller (a).
                let fallback =
                    format!("{} -> {} ({})", edge.target_a, edge.target_b, edge.relation);
                insert_directed(prs_b, prs_a, &all_evidence, &fallback);
            }
            Some("b_calls_a") => {
                // target_b calls target_a => callee (a) lands before caller (b).
                let fallback =
                    format!("{} -> {} ({})", edge.target_b, edge.target_a, edge.relation);
                insert_directed(prs_a, prs_b, &all_evidence, &fallback);
            }
            Some("bidirectional") => {
                let files_a = oid_to_files.get(&edge.target_a);
                let files_b = oid_to_files.get(&edge.target_b);
                let a_to_b: Vec<String> = edge
                    .caller_callee_edges
                    .iter()
                    .filter(|link| {
                        files_a
                            .is_some_and(|fa| fa.contains(&normalize_graph_path(&link.caller_file)))
                            && files_b.is_some_and(|fb| {
                                fb.contains(&normalize_graph_path(&link.callee_file))
                            })
                    })
                    .map(format_symbol_link_evidence)
                    .collect();
                let b_to_a: Vec<String> = edge
                    .caller_callee_edges
                    .iter()
                    .filter(|link| {
                        files_b
                            .is_some_and(|fb| fb.contains(&normalize_graph_path(&link.caller_file)))
                            && files_a.is_some_and(|fa| {
                                fa.contains(&normalize_graph_path(&link.callee_file))
                            })
                    })
                    .map(format_symbol_link_evidence)
                    .collect();
                let ev_ab = if a_to_b.is_empty() {
                    &all_evidence
                } else {
                    &a_to_b
                };
                let ev_ba = if b_to_a.is_empty() {
                    &all_evidence
                } else {
                    &b_to_a
                };
                let fb_ab = format!("{} -> {} ({})", edge.target_a, edge.target_b, edge.relation);
                let fb_ba = format!("{} -> {} ({})", edge.target_b, edge.target_a, edge.relation);
                insert_directed(prs_b, prs_a, ev_ab, &fb_ab);
                insert_directed(prs_a, prs_b, ev_ba, &fb_ba);
            }
            _ => {}
        }
    }
}

/// Queries the live DevMap SQLite store and CSR sidecar read-only via
/// `devmap_query::plan_merge_queue`, grouping resolved PR candidates by
/// `base_oid` and dropping the store immediately before returning.
fn try_extract_live_devmap_pr_edges(
    repo: &Path,
    candidates: &[OrderCandidate],
    pr_cap: usize,
    deadline: Instant,
) -> LiveDevmapOutcome {
    let db_path = crate::codeintel::devmap_db_path(&repo.to_string_lossy());
    if !db_path.is_file() {
        return LiveDevmapOutcome::Absent;
    }

    let csr_path = devmap_store::Store::csr_sidecar_path(&db_path);
    if !csr_path.is_file() {
        return LiveDevmapOutcome::Degraded(
            "Live DevMap CSR sidecar not found; falling back to static DevMap artifacts".into(),
        );
    }

    let store = match devmap_store::Store::open_read_only(&db_path) {
        Ok(s) => s,
        Err(err) => {
            return LiveDevmapOutcome::Degraded(format!(
                "Could not open live DevMap store read-only ({err}); falling back to static DevMap artifacts"
            ));
        }
    };

    match store.open_latest_csr_sidecar() {
        Ok(Some(_)) => {}
        Ok(None) => {
            drop(store);
            return LiveDevmapOutcome::Degraded(
                "Live DevMap CSR sidecar is unavailable or unverified; falling back to static DevMap artifacts"
                    .into(),
            );
        }
        Err(err) => {
            drop(store);
            return LiveDevmapOutcome::Degraded(format!(
                "Live DevMap CSR sidecar could not be opened ({err}); falling back to static DevMap artifacts"
            ));
        }
    }

    // Group resolved candidates by base_oid deterministically.
    let mut base_ref_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut groups: BTreeMap<String, Vec<&OrderCandidate>> = BTreeMap::new();
    for c in candidates {
        if !is_full_oid(&c.head_oid) {
            continue;
        }
        let resolved_base = if let Some(ref oid) = c.base_oid {
            if is_full_oid(oid) {
                Some(oid.clone())
            } else {
                None
            }
        } else {
            base_ref_cache
                .entry(c.base_ref.clone())
                .or_insert_with(|| resolve_base_oid_for_order(repo, &c.base_ref, "origin"))
                .clone()
        };
        if let Some(base_oid) = resolved_base {
            groups.entry(base_oid).or_default().push(c);
        }
    }

    let mut edge_map: BTreeMap<(u64, u64), (&'static str, BTreeSet<String>)> = BTreeMap::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut any_verified_group = groups.is_empty();
    let mut first_degraded_reason: Option<String> = None;

    for (base_oid, mut group) in groups {
        group.sort_by_key(|c| c.number);
        let mut targets: Vec<String> = Vec::new();
        let mut oid_to_prs: HashMap<String, Vec<u64>> = HashMap::new();
        let mut oid_to_files: HashMap<String, HashSet<String>> = HashMap::new();

        for c in &group {
            let entry = oid_to_prs.entry(c.head_oid.clone()).or_default();
            if entry.is_empty() {
                targets.push(c.head_oid.clone());
            }
            entry.push(c.number);
            let files_entry = oid_to_files.entry(c.head_oid.clone()).or_default();
            for f in &c.changed_files {
                files_entry.insert(normalize_graph_path(f));
            }
        }

        if targets.len() < 2 {
            let store_head = store.latest_generation_head_sha().ok().flatten();
            if store_head.as_deref() == Some(base_oid.as_str()) {
                any_verified_group = true;
            } else if first_degraded_reason.is_none() {
                first_degraded_reason = Some(format!(
                    "Live DevMap store HEAD ({}) does not match PR base commit ({}); falling back to static DevMap artifacts",
                    store_head.as_deref().unwrap_or("none"),
                    &base_oid[..base_oid.len().min(12)]
                ));
            }
            continue;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if first_degraded_reason.is_none() {
                first_degraded_reason = Some(
                    "Live DevMap merge-queue planning wall-clock budget exceeded; falling back to static DevMap artifacts"
                        .into(),
                );
            }
            break;
        }
        let budget_ms = u64::try_from(remaining.as_millis())
            .unwrap_or(u64::MAX)
            .clamp(1, devmap_query::DEFAULT_MERGE_QUEUE_BUDGET_MS);

        let opts = devmap_query::MergeQueuePlanOptions {
            base_ref: Some(base_oid.clone()),
            max_targets: pr_cap.max(1),
            budget_ms,
            include_merge_tree: false,
            ..Default::default()
        };

        match devmap_query::plan_merge_queue(repo, &store, &targets, &opts) {
            Ok(report) if is_live_merge_queue_plan_usable(&report) => {
                any_verified_group = true;
                if !report.verified && !warnings.iter().any(|w| w == UNPARSED_PLAN_WARNING) {
                    warnings.push(UNPARSED_PLAN_WARNING.into());
                }
                if report.truncated {
                    warnings.push(format!(
                        "Live DevMap merge-queue plan truncated ({} of {} targets analyzed for base {})",
                        report.targets_analyzed,
                        report.targets_requested,
                        &base_oid[..base_oid.len().min(12)]
                    ));
                }
                collect_merge_queue_edges(&report, &oid_to_prs, &oid_to_files, &mut edge_map);
            }
            Ok(report) => {
                let reason = report
                    .degraded_reason
                    .unwrap_or_else(|| "Live DevMap merge-queue plan could not be verified".into());
                if first_degraded_reason.is_none() {
                    first_degraded_reason = Some(format!(
                        "Live DevMap merge-queue plan degraded ({reason}); falling back to static DevMap artifacts"
                    ));
                }
            }
            Err(err) => {
                if first_degraded_reason.is_none() {
                    first_degraded_reason = Some(format!(
                        "Live DevMap merge-queue plan failed ({err}); falling back to static DevMap artifacts"
                    ));
                }
            }
        }
    }

    if !any_verified_group {
        drop(store);
        return LiveDevmapOutcome::Degraded(first_degraded_reason.unwrap_or_else(|| {
            "Live DevMap store could not verify PR base commits; falling back to static DevMap artifacts"
                .into()
        }));
    }

    if let Some(reason) = first_degraded_reason {
        warnings.push(reason);
    }

    // Check changed-file indexing coverage against the live store before dropping it.
    let mut indexed_cache: HashMap<String, bool> = HashMap::new();
    let mut unindexed_per_pr: HashMap<u64, usize> = HashMap::new();
    let mut all_unindexed: BTreeSet<String> = BTreeSet::new();
    for c in candidates {
        let mut unindexed = 0usize;
        for f in &c.changed_files {
            let norm = normalize_graph_path(f);
            let is_indexed = *indexed_cache
                .entry(norm.clone())
                .or_insert_with(|| store.latest_path_is_indexed(&norm).unwrap_or(false));
            if !is_indexed {
                unindexed += 1;
                all_unindexed.insert(norm);
            }
        }
        unindexed_per_pr.insert(c.number, unindexed);
    }

    // Drop the read-only store immediately after querying.
    drop(store);

    let dependencies = edge_map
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

    LiveDevmapOutcome::Used(LiveDevmapExtraction {
        dependencies,
        unindexed_per_pr,
        unindexed_files: all_unindexed.into_iter().collect(),
        warnings,
    })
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
) -> (
    Vec<PrConflictPair>,
    usize,
    usize,
    bool,
    bool,
    Option<String>,
) {
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..candidates.len() {
        for j in (i + 1)..candidates.len() {
            pairs.push((i, j));
        }
    }
    let pairs_total = pairs.len();
    if pairs_total == 0 {
        return (Vec::new(), 0, 0, false, false, None);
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
        return (
            unknowns,
            pairs_total,
            0,
            pairs_total > max_pairs,
            false,
            Some(msg),
        );
    }

    let started = Instant::now();
    let overall = started.checked_add(budget).unwrap_or(started);
    let selected: Vec<(usize, usize)> = pairs.into_iter().take(max_pairs).collect();
    let mut truncated = selected.len() < pairs_total;
    let mut budget_exceeded = false;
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
                        budget_exceeded = true;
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
                return (
                    flattened,
                    pairs_total,
                    pairs_checked,
                    truncated,
                    true,
                    Some(msg),
                );
            }
        }
    }

    let flattened = results.into_iter().flatten().collect();
    (
        flattened,
        pairs_total,
        pairs_checked,
        truncated,
        budget_exceeded,
        None,
    )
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

/// Whether `pair` has no verdict because the host was busy or time ran out, so
/// that asking again may give one.
fn is_unknown_for_now(pair: &PrConflictPair) -> bool {
    pair.state == "unknown"
        && pair.reason.as_deref().is_some_and(|reason| {
            is_deferred_under_load(reason)
                || reason == QuarantineError::DeadlineExceeded.to_string()
        })
}

fn commit_exists_locally(repo: &Path, oid: &str) -> bool {
    is_full_oid(oid)
        && git_captured(repo, &["cat-file", "-e", &format!("{oid}^{{commit}}")])
            .map(|r| r.success)
            .unwrap_or(false)
}

fn file_artifact_fingerprint(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "missing".to_string();
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let len = meta.len();
    if len <= MAX_DEVMAP_FINGERPRINT_HASH_BYTES {
        if let Ok(bytes) = std::fs::read(path) {
            let digest = Sha256::digest(&bytes);
            let digest = waylode_protocol::canonical::hex_encode(&digest);
            return format!("{mtime}:{len}:{digest}");
        }
    }
    format!("{mtime}:{len}")
}

fn file_metadata_fingerprint(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "missing".to_string();
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{mtime}:{}", meta.len())
}

fn live_devmap_generation_fingerprint(db_path: &Path) -> String {
    if !db_path.is_file() {
        return "missing".to_string();
    }
    match devmap_store::Store::open_read_only_probe(db_path, devmap_store::ReaderMemory::CURRENT) {
        Ok(store) => {
            let gen_part = match store.latest_generation_identity() {
                Ok(Some((id, created_at))) => format!("{id}:{created_at:.6}"),
                Ok(None) => "empty".to_string(),
                Err(_) => "err".to_string(),
            };
            let head_part = store
                .latest_generation_head_sha()
                .ok()
                .flatten()
                .unwrap_or_default();
            drop(store);
            format!("{gen_part}:{head_part}")
        }
        Err(_) => "unreadable".to_string(),
    }
}

/// Fingerprints a SQLite `-wal` sidecar by its uncheckpointed frame payload.
///
/// Opening a WAL-mode database read-only may materialize an empty (0-byte)
/// `-wal` sidecar without any new writes; treating absent and 0-byte `-wal`
/// files identically as `"empty"` prevents read-only queries from perturbing
/// the cache key while still invalidating immediately on any non-empty WAL
/// write.
fn wal_artifact_fingerprint(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "empty".to_string();
    };
    let len = meta.len();
    if len == 0 {
        return "empty".to_string();
    }
    if len <= MAX_DEVMAP_FINGERPRINT_HASH_BYTES {
        if let Ok(bytes) = std::fs::read(path) {
            let digest = Sha256::digest(&bytes);
            let digest = waylode_protocol::canonical::hex_encode(&digest);
            return format!("{len}:{digest}");
        }
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{mtime}:{len}")
}

/// Computes a deterministic fingerprint of the repository's DevMap state — live
/// SQLite database generation, WAL state, CSR sidecar, and legacy JSON exports
/// (`code_graph.json` and `repo_map.json`) — so `PrCoordinator` invalidates
/// cached order snapshots immediately whenever DevMap changes.
pub(crate) fn devmap_artifact_fingerprint(repo: &Path) -> String {
    let db_path = crate::codeintel::devmap_db_path(&repo.to_string_lossy());
    let db_sig = file_metadata_fingerprint(&db_path);
    let gen_sig = live_devmap_generation_fingerprint(&db_path);
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_sig = wal_artifact_fingerprint(Path::new(&wal_os));
    let csr_sig = file_artifact_fingerprint(&devmap_store::Store::csr_sidecar_path(&db_path));
    let cg_sig = file_artifact_fingerprint(&code_graph_path(repo));
    let resolved_rm = repo_map_path(repo);
    let rm_sig = file_artifact_fingerprint(&resolved_rm);
    let legacy_rm = repo.join(".devcouncil/repo_map.json");
    let legacy_rm_sig = if legacy_rm != resolved_rm {
        file_artifact_fingerprint(&legacy_rm)
    } else {
        String::new()
    };
    format!(
        "db={db_sig}|gen={gen_sig}|wal={wal_sig}|csr={csr_sig}|cg={cg_sig}|rm={rm_sig}|lrm={legacy_rm_sig}"
    )
}

/// Builds a deterministic cache key for a repo-level [`PrOrderReport`] snapshot
/// keyed by canonical repo path, DevMap artifact fingerprint, truncation state,
/// and sorted `(pr_number, head_oid, base_oid)` tuples.
///
/// Keying by resolved `base_oid` (`base_sha`) rather than raw `base_ref` names
/// lets live GitHub PR ordering (`order_pull_requests`) and local-ref
/// orchestration (`plan_dry_run`) share cached snapshots for identical commits.
pub(crate) fn build_snapshot_key(
    repo: &Path,
    prs: &[PrSnapshotEntry],
    base_oids: &HashMap<u64, String>,
    prs_total: usize,
    prs_truncated: bool,
) -> String {
    let mut hasher = Sha256::new();
    let canonical = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update(b"|");
    hasher.update(devmap_artifact_fingerprint(repo).as_bytes());
    hasher.update(format!("|total={prs_total}|trunc={prs_truncated}|").as_bytes());

    let mut entries: Vec<(u64, &str, &str)> = prs
        .iter()
        .map(|pr| {
            let base_oid = base_oids.get(&pr.number).map(String::as_str).unwrap_or("");
            (pr.number, pr.head_oid.as_str(), base_oid)
        })
        .collect();
    entries.sort_by_key(|(num, _, _)| *num);
    for (num, head_oid, base_oid) in entries {
        hasher.update(format!("{num}:{head_oid}:{base_oid};").as_bytes());
    }
    waylode_protocol::canonical::hex_encode(&hasher.finalize())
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
        ListedPrs {
            total: prs_total,
            truncated: prs_truncated,
        },
        PrSnapshotOptions {
            max_prs: MAX_ORDER_PRS,
            max_pairs,
            budget,
        },
        None,
    )
    .0
}

pub(crate) fn compute_pr_order_report_with_coordinator(
    repo: &Path,
    candidates: Vec<OrderCandidate>,
    listed: ListedPrs,
    options: PrSnapshotOptions,
    coordinator: Option<&PrCoordinator>,
) -> (PrOrderReport, bool) {
    let ListedPrs {
        total: prs_total,
        truncated: prs_truncated,
    } = listed;
    let PrSnapshotOptions {
        max_prs: pr_cap,
        max_pairs,
        budget,
    } = options;
    let mut warnings: Vec<String> = Vec::new();
    if prs_truncated {
        warnings.push(format!(
            "Open pull request count ({prs_total}) exceeded cap ({pr_cap}); ordering is truncated"
        ));
    }

    let started = Instant::now();
    let overall_deadline = started.checked_add(budget).unwrap_or(started);

    let (conflicts, pairs_total, pairs_checked, pairs_truncated, budget_exceeded, merge_warning) =
        run_pairwise_pr_merges_cached(repo, &candidates, max_pairs, budget, coordinator);
    if let Some(w) = merge_warning {
        warnings.push(w);
    }
    if pairs_truncated {
        warnings.push(format!(
            "Pairwise conflict check truncated ({pairs_checked}/{pairs_total} pairs checked, cap {max_pairs})"
        ));
    }

    let (devmap_available, dependencies, unindexed_per_pr, unindexed_files) =
        match try_extract_live_devmap_pr_edges(repo, &candidates, pr_cap, overall_deadline) {
            LiveDevmapOutcome::Used(live) => {
                warnings.extend(live.warnings);
                (
                    true,
                    live.dependencies,
                    live.unindexed_per_pr,
                    live.unindexed_files,
                )
            }
            outcome @ (LiveDevmapOutcome::Absent | LiveDevmapOutcome::Degraded(_)) => {
                if let LiveDevmapOutcome::Degraded(reason) = outcome {
                    warnings.push(reason);
                }
                let devmap_graph = load_devmap_dep_graph(repo);
                let available = devmap_graph.available;
                if let Some(ref w) = devmap_graph.warning {
                    warnings.push(w.clone());
                }
                let (deps, unindexed_map, unindexed_list, advisory_warnings) =
                    extract_devmap_pr_edges(&candidates, &devmap_graph);
                warnings.extend(advisory_warnings);
                (available, deps, unindexed_map, unindexed_list)
            }
        };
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
    (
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
        },
        budget_exceeded,
    )
}

/// Core cached ordering pipeline operating on unified [`PrSnapshotEntry`]
/// metadata (from either live GitHub API or locally synced `refs/waylode/pr/*`
/// refs).
pub(crate) fn order_snapshot_entries_with_coordinator<F>(
    repo: &Path,
    remote_name: &str,
    mut entries: Vec<PrSnapshotEntry>,
    listed: ListedPrs,
    options: PrSnapshotOptions,
    coordinator: &PrCoordinator,
    mut fetch_pr_head: F,
) -> PrOrderReport
where
    F: FnMut(&mut StagingRefSet, &str, u64) -> Result<String, String>,
{
    let effective_total = listed.total.max(entries.len());
    let effective_truncated = listed.truncated || entries.len() > options.max_prs;
    if entries.len() > options.max_prs {
        entries.sort_by_key(|e| e.number);
        entries.truncate(options.max_prs);
    }

    let mut base_ref_cache: HashMap<String, String> = HashMap::new();
    let mut base_oids: HashMap<u64, String> = HashMap::new();
    for pr in &entries {
        if let Some(ref oid) = pr.base_oid {
            if is_full_oid(oid) {
                base_oids.insert(pr.number, oid.clone());
                continue;
            }
        }
        if let Some(cached_oid) = base_ref_cache.get(&pr.base_ref) {
            base_oids.insert(pr.number, cached_oid.clone());
        } else if let Some(oid) = resolve_base_oid_for_order(repo, &pr.base_ref, remote_name) {
            base_ref_cache.insert(pr.base_ref.clone(), oid.clone());
            base_oids.insert(pr.number, oid);
        }
    }

    let snapshot_key = build_snapshot_key(
        repo,
        &entries,
        &base_oids,
        effective_total,
        effective_truncated,
    );
    if let Some(cached) = coordinator.get_order_snapshot(&snapshot_key) {
        return cached;
    }

    let mut staging = StagingRefSet::new(repo.to_path_buf());
    let mut candidates = Vec::with_capacity(entries.len());

    for pr in entries {
        let mut head_oid = pr.head_oid.clone();
        let mut fetch_error = None;
        let base_oid = base_oids.get(&pr.number).map(String::as_str);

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
            head_ref: pr.head_ref,
            base_ref: pr.base_ref,
            head_oid,
            base_oid: base_oid.map(str::to_string),
            url: pr.url,
            is_draft: pr.is_draft,
            changed_files,
            fetch_error,
        });
    }

    let (report, budget_exceeded) = compute_pr_order_report_with_coordinator(
        repo,
        candidates,
        ListedPrs {
            total: effective_total,
            truncated: effective_truncated,
        },
        options,
        Some(coordinator),
    );

    // Explicitly drop staging refs before returning so cleanup is guaranteed.
    drop(staging);

    // Only cache complete, available snapshots without transient fetch or budget errors.
    if report.available
        && !budget_exceeded
        && report.order.iter().all(|e| e.fetch_error.is_none())
        && !report.conflicts.iter().any(is_unknown_for_now)
    {
        coordinator.put_order_snapshot(snapshot_key, &report);
    }

    report
}

impl From<GhOrderPr> for PrSnapshotEntry {
    fn from(pr: GhOrderPr) -> Self {
        Self {
            number: pr.number,
            title: pr.title,
            head_ref: pr.head_ref_name,
            base_ref: pr.base_ref_name,
            head_oid: pr.head_ref_oid,
            base_oid: None,
            url: pr.url,
            is_draft: pr.is_draft,
        }
    }
}

#[cfg(test)]
fn order_prs_with_coordinator<F>(
    repo: &Path,
    remote_name: &str,
    prs: Vec<GhOrderPr>,
    prs_total: usize,
    prs_truncated: bool,
    coordinator: &PrCoordinator,
    fetch_pr_head: F,
) -> PrOrderReport
where
    F: FnMut(&mut StagingRefSet, &str, u64) -> Result<String, String>,
{
    let entries: Vec<PrSnapshotEntry> = prs.into_iter().map(PrSnapshotEntry::from).collect();
    order_snapshot_entries_with_coordinator(
        repo,
        remote_name,
        entries,
        ListedPrs {
            total: prs_total,
            truncated: prs_truncated,
        },
        PrSnapshotOptions::default(),
        coordinator,
        fetch_pr_head,
    )
}

/// Computes a repo-level [`PrOrderReport`] from locally synced `refs/waylode/pr/*`
/// (and legacy `refs/remotes/pr/*`) refs without invoking `gh` or network fetches.
pub(crate) fn order_local_refs_with_coordinator(
    repo_path: &str,
    base_ref: Option<&str>,
    pr_numbers: Option<&[u64]>,
    options: PrSnapshotOptions,
    coordinator: &PrCoordinator,
) -> Result<PrOrderReport, CommandError> {
    let list = super::orchestrate::list_prs(&super::orchestrate::PrListRequest {
        repo_path: repo_path.to_string(),
        base_ref: base_ref.map(str::to_string),
        locked_branches: Vec::new(),
    })?;
    let repo = PathBuf::from(&list.repo_path);
    let base_sha = git_text(
        &repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", list.base_ref),
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| is_full_oid(s));

    let mut entries: Vec<PrSnapshotEntry> = list
        .prs
        .into_iter()
        .map(|pr| PrSnapshotEntry {
            number: pr.number,
            title: pr.title,
            head_ref: pr.ref_name,
            base_ref: pr.base_ref,
            head_oid: pr.head_sha,
            base_oid: base_sha.clone(),
            url: String::new(),
            is_draft: false,
        })
        .collect();

    if let Some(filter) = pr_numbers {
        if !filter.is_empty() {
            let allowed: HashSet<u64> = filter.iter().copied().collect();
            entries.retain(|pr| allowed.contains(&pr.number));
        }
    }

    let prs_total = entries.len();
    let prs_truncated = prs_total > options.max_prs;
    if prs_truncated {
        entries.sort_by_key(|e| e.number);
        entries.truncate(options.max_prs);
    }

    let report = order_snapshot_entries_with_coordinator(
        &repo,
        "origin",
        entries,
        ListedPrs {
            total: prs_total,
            truncated: prs_truncated,
        },
        options,
        coordinator,
        |_staging, _rname, num| {
            Err(format!(
                "local commit for PR #{num} is missing in offline mode"
            ))
        },
    );
    Ok(report)
}

/// Computes a repo-level [`PrOrderReport`] via `PrCoordinator`, preferring live
/// GitHub PR metadata when `gh` is available and falling back to local
/// `refs/waylode/pr/*` refs when `gh` is unavailable or offline.
pub(crate) fn order_repo_snapshot_with_coordinator(
    repo_path: &str,
    pr_numbers: Option<&[u64]>,
    options: PrSnapshotOptions,
    coordinator: &PrCoordinator,
) -> Result<PrOrderReport, CommandError> {
    // Pull request reads need the repository trusted (owner, 2026-12-22). Asked
    // here, so the answer is the same with and without `gh` on the machine.
    let repo = crate::engine::validate_repo(repo_path)?;
    let fallback_or_unavailable = |reason: String| -> Result<PrOrderReport, CommandError> {
        if let Ok(mut local_report) =
            order_local_refs_with_coordinator(repo_path, None, pr_numbers, options, coordinator)
        {
            if local_report.available && local_report.prs_total > 0 {
                local_report
                    .warnings
                    .push(format!("Using local refs/waylode/pr/* fallback ({reason})"));
                return Ok(local_report);
            }
        }
        Ok(PrOrderReport::unavailable(reason))
    };

    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return fallback_or_unavailable(reason);
    }
    let named = match find_named_github_remote(&repo)? {
        Some(named) => named,
        None => return fallback_or_unavailable("No GitHub remote configured".to_string()),
    };
    let (remote, remote_name) = (named.github, named.name);

    let fetch_limit = options.max_prs.saturating_add(1).to_string();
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
        Err(err) => return fallback_or_unavailable(err.into_message()),
    };

    let mut prs: Vec<GhOrderPr> = match serde_json::from_slice(&stdout) {
        Ok(parsed) => parsed,
        Err(err) => {
            return fallback_or_unavailable(format!("Could not parse gh pr list output: {err}"));
        }
    };

    if let Some(filter) = pr_numbers {
        if !filter.is_empty() {
            let allowed: HashSet<u64> = filter.iter().copied().collect();
            prs.retain(|pr| allowed.contains(&pr.number));
        }
    }

    let prs_total = prs.len();
    let prs_truncated = prs.len() > options.max_prs;
    prs.truncate(options.max_prs);

    let entries: Vec<PrSnapshotEntry> = prs.into_iter().map(PrSnapshotEntry::from).collect();
    let report = order_snapshot_entries_with_coordinator(
        &repo,
        &remote_name,
        entries,
        ListedPrs {
            total: prs_total,
            truncated: prs_truncated,
        },
        options,
        coordinator,
        |staging, rname, num| staging.fetch_pr_head(rname, num),
    );
    Ok(report)
}

/// Computes cross-PR conflicts and DevMap-grounded topological merge order for
/// open pull requests in `repo_path`, backed by the shared [`PrCoordinator`] cache.
pub fn order_pull_requests(
    repo_path: &str,
    pr_numbers: Option<&[u64]>,
) -> Result<PrOrderReport, CommandError> {
    let coordinator = PrCoordinator::for_repo(repo_path);
    coordinator.order_snapshot(repo_path, pr_numbers, PrSnapshotOptions::default())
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
                base_oid: None,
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
                base_oid: None,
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
                base_oid: None,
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
                base_oid: None,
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
    fn coordinator_local_ref_snapshot_shares_cache_with_live_entries_and_works_offline() {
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
        let oid_10 = make_commit(root, "src/app.rs", "pub fn app() { /* 10 */ }\n", "pr10");
        git_in(root, &["update-ref", "refs/waylode/pr/10/head", &oid_10]);

        // PR #20 modifies src/core.rs (upstream)
        git_in(root, &["checkout", "-b", "pr-20", &base_branch]);
        let oid_20 = make_commit(root, "src/core.rs", "pub fn core() { /* 20 */ }\n", "pr20");
        git_in(root, &["update-ref", "refs/waylode/pr/20/head", &oid_20]);

        // Write DevMap code_graph.json where src/app.rs imports src/core.rs
        let cg_path = code_graph_path(root);
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_vec(&json!({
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

        let cache_dir = tempfile::tempdir().unwrap();
        let coord = PrCoordinator::with_cache_dir(
            root.to_path_buf(),
            cache_dir.path().to_path_buf(),
            10 * 1024 * 1024,
        );

        // 1. Prime cache via live-metadata-style GhOrderPr entries (base_ref = branch name).
        let live_prs = vec![
            GhOrderPr {
                number: 10,
                title: "PR 10".into(),
                head_ref_name: "pr-10".into(),
                base_ref_name: base_branch.clone(),
                head_ref_oid: oid_10.clone(),
                is_draft: false,
                url: "https://github.com/o/r/pull/10".into(),
            },
            GhOrderPr {
                number: 20,
                title: "PR 20".into(),
                head_ref_name: "pr-20".into(),
                base_ref_name: base_branch.clone(),
                head_ref_oid: oid_20.clone(),
                is_draft: false,
                url: "https://github.com/o/r/pull/20".into(),
            },
        ];
        let live_report = order_prs_with_coordinator(
            root,
            "origin",
            live_prs,
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(!live_report.from_cache);
        assert!(live_report.devmap_available);
        let live_order: Vec<u64> = live_report.order.iter().map(|e| e.number).collect();
        assert_eq!(live_order, vec![20, 10]);

        // 2. Offline local-ref snapshot against refs/waylode/pr/* hits the exact same cache!
        let local_report = coord
            .order_snapshot_from_local_refs(
                &root.to_string_lossy(),
                Some(&base_branch),
                None,
                PrSnapshotOptions::for_orchestration(ORDER_TOTAL_BUDGET),
            )
            .expect("local ref snapshot");
        assert!(
            local_report.from_cache,
            "local-ref snapshot must reuse cached PrOrderReport for matching base_sha & head_oids"
        );
        let local_order: Vec<u64> = local_report.order.iter().map(|e| e.number).collect();
        assert_eq!(local_order, vec![20, 10]);
        assert_eq!(local_report.dependencies, live_report.dependencies);
    }

    #[test]
    fn a_pair_the_host_was_too_busy_for_keeps_the_order_out_of_the_cache() {
        let pair = |state: &str, reason: Option<String>| PrConflictPair {
            pr_a: 1,
            pr_b: 2,
            state: state.into(),
            paths: Vec::new(),
            paths_total: 0,
            reason,
        };
        let deferred = "git merge-tree deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner";
        assert!(is_unknown_for_now(&pair("unknown", Some(deferred.into()))));
        let late = QuarantineError::DeadlineExceeded.to_string();
        assert!(is_unknown_for_now(&pair("unknown", Some(late))));
        let unrelated = "git merge-tree exited 128: refusing to merge unrelated histories";
        assert!(!is_unknown_for_now(&pair(
            "unknown",
            Some(unrelated.into())
        )));
        assert!(!is_unknown_for_now(&pair("clean", None)));
    }

    #[test]
    fn coordinator_snapshot_respects_configurable_max_prs_and_warns_on_truncation() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "base.txt", "0\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let base_sha = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let mut entries = Vec::new();
        for n in 1..=4u64 {
            git_in(root, &["checkout", "-b", &format!("cap-{n}"), &base_branch]);
            let oid = make_commit(root, &format!("cap_{n}.txt"), "x\n", &format!("cap {n}"));
            entries.push(PrSnapshotEntry {
                number: n,
                title: format!("PR {n}"),
                head_ref: format!("cap-{n}"),
                base_ref: base_branch.clone(),
                head_oid: oid,
                base_oid: Some(base_sha.clone()),
                url: String::new(),
                is_draft: false,
            });
        }

        let cache_dir = tempfile::tempdir().unwrap();
        let coord = PrCoordinator::with_cache_dir(
            root.to_path_buf(),
            cache_dir.path().to_path_buf(),
            10 * 1024 * 1024,
        );

        let opts = PrSnapshotOptions {
            max_prs: 2,
            max_pairs: MAX_MERGE_PAIRS,
            budget: ORDER_TOTAL_BUDGET,
        };
        let report = coord.order_snapshot_from_entries(root, entries, opts);
        assert!(report.truncated);
        assert_eq!(report.prs_total, 4);
        assert_eq!(report.prs_analyzed, 2);
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("exceeded cap (2)") && w.contains("truncated")),
            "expected explicit truncation warning naming cap (2), got: {:?}",
            report.warnings
        );
    }

    /// Seeds a minimal live DevMap SQLite store + CSR sidecar (without any
    /// `code_graph.json` or `repo_map.json`) where `src/caller.rs::call_core`
    /// calls `src/callee.rs::core_helper`.
    fn seed_live_devmap_store_and_csr(root: &Path) -> String {
        let canon = root.canonicalize().unwrap();
        let head_sha = git_text(&canon, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let scanned = devmap_extract::scan_tree(&canon).unwrap();
        let hashes: BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();

        let db = crate::codeintel::devmap_db_path(&canon.to_string_lossy());
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db).unwrap();
        store.bind_repo_root(&canon).unwrap();
        drop(store);

        let root_str = canon.to_string_lossy().into_owned();
        let caller_len = fs::read_to_string(canon.join("src/caller.rs"))
            .unwrap()
            .len() as i64;
        let callee_len = fs::read_to_string(canon.join("src/callee.rs"))
            .unwrap()
            .len() as i64;

        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 1.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":2,"total_symbols":2,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root_str,
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);

        let entries = [
            ("src/caller.rs", "call_core", caller_len),
            ("src/callee.rs", "core_helper", callee_len),
        ];
        for (idx, (path, sym, span_end)) in entries.iter().enumerate() {
            let id = (idx + 1) as i64;
            let raw_hash = *hashes.get(*path).expect("scanned hash");
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            let extraction_json = json!({
                "file_path": *path,
                "language": "rust",
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [{
                    "name": *sym,
                    "qualified_name": format!("{path}::{sym}"),
                    "kind": "Function",
                    "span": { "start_byte": 0, "end_byte": *span_end as usize },
                    "is_exported": true
                }],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
                (
                    id,
                    raw_hash as i64,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            let qname = format!("{path}::{sym}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
                (id, *sym, &qname, *span_end),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (id << 24, *sym, &qname, *path),
            )
            .unwrap();
        }
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES
               (0, 1, 2, 'call_core', 'core_helper', 'Calls', 0.95, 1, NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        let store = devmap_store::Store::open(&db).unwrap();
        let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
        let csr_path = devmap_store::Store::csr_sidecar_path(&db);
        edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
        drop(store);
        head_sha
    }

    #[test]
    fn live_devmap_store_orders_callee_before_caller_without_json_artifacts() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(
            root,
            "src/callee.rs",
            "pub fn core_helper() -> i32 { 1 }\n",
            "base callee",
        );
        make_commit(
            root,
            "src/caller.rs",
            "pub fn call_core() -> i32 { crate::callee::core_helper() }\n",
            "base caller",
        );
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let base_sha = seed_live_devmap_store_and_csr(root);

        assert!(!code_graph_path(root).exists());
        assert!(!crate::devmap::repo_map_path(root).exists());

        // PR #10 modifies caller (downstream).
        git_in(root, &["checkout", "-b", "pr-10", &base_branch]);
        let oid_10 = make_commit(
            root,
            "src/caller.rs",
            "pub fn call_core() -> i32 { crate::callee::core_helper() + 10 }\n",
            "pr10 caller",
        );

        // PR #20 modifies callee (upstream).
        git_in(root, &["checkout", "-b", "pr-20", &base_branch]);
        let oid_20 = make_commit(
            root,
            "src/callee.rs",
            "pub fn core_helper() -> i64 { 42 }\n",
            "pr20 callee",
        );
        git_in(root, &["checkout", &base_branch]);

        let candidates = vec![
            OrderCandidate {
                number: 10,
                title: "Caller PR".into(),
                head_ref: "pr-10".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_10,
                base_oid: None,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["src/caller.rs".into()],
                fetch_error: None,
            },
            OrderCandidate {
                number: 20,
                title: "Callee PR".into(),
                head_ref: "pr-20".into(),
                base_ref: base_branch,
                head_oid: oid_20,
                base_oid: None,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["src/callee.rs".into()],
                fetch_error: None,
            },
        ];

        let report = compute_pr_order_report(
            root,
            candidates,
            2,
            false,
            MAX_MERGE_PAIRS,
            ORDER_TOTAL_BUDGET,
        );

        assert!(report.ok, "report should succeed: {:?}", report.warnings);
        assert!(
            report.devmap_available,
            "live DevMap store + CSR should be detected without JSON exports; warnings={:?}",
            report.warnings
        );
        assert!(
            report.cycles.is_empty(),
            "unexpected cycles: {:?}",
            report.cycles
        );

        let ordered_nums: Vec<u64> = report.order.iter().map(|e| e.number).collect();
        assert_eq!(
            ordered_nums,
            vec![20, 10],
            "callee PR #20 must rank before caller PR #10 via live DevMap CSR; deps={:?}",
            report.dependencies
        );
        assert!(
            report.dependencies.iter().any(|e| {
                e.upstream_pr == 20
                    && e.downstream_pr == 10
                    && e.basis == "symbol_call"
                    && !e.evidence.is_empty()
            }),
            "expected symbol_call edge 20 -> 10 with symbol evidence, got: {:?}",
            report.dependencies
        );
        assert_eq!(
            report
                .warnings
                .iter()
                .filter(|w| *w == UNPARSED_PLAN_WARNING)
                .count(),
            1,
            "an unverified plan must say so: {:?}",
            report.warnings
        );

        // The words of the vendored planner decide whether its plan is taken. Ask it, so
        // that a re-vendored crate that says it in other words fails here.
        let canon = root.canonicalize().unwrap();
        let db = crate::codeintel::devmap_db_path(&canon.to_string_lossy());
        let store = devmap_store::Store::open_read_only(&db).unwrap();
        let heads: Vec<String> = ["pr-10", "pr-20"]
            .iter()
            .map(|b| {
                git_text(root, &["rev-parse", b])
                    .unwrap()
                    .trim()
                    .to_string()
            })
            .collect();
        let plan = devmap_query::plan_merge_queue(
            &canon,
            &store,
            &heads,
            &devmap_query::MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                include_merge_tree: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!plan.verified);
        let reason = plan.degraded_reason.as_deref().unwrap_or_default();
        assert!(reason.contains(PARSE_FREE_REASON), "{reason}");
        assert!(is_live_merge_queue_plan_usable(&plan));
    }

    #[test]
    fn order_cache_invalidates_when_live_devmap_store_generation_advances() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(
            root,
            "src/callee.rs",
            "pub fn core_helper() -> i32 { 1 }\n",
            "base callee",
        );
        make_commit(
            root,
            "src/caller.rs",
            "pub fn call_core() -> i32 { crate::callee::core_helper() }\n",
            "base caller",
        );
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let base_sha = seed_live_devmap_store_and_csr(root);

        git_in(root, &["checkout", "-b", "feat/caller", &base_branch]);
        let oid_10 = make_commit(
            root,
            "src/caller.rs",
            "pub fn call_core() -> i32 { crate::callee::core_helper() + 1 }\n",
            "pr10",
        );
        git_in(root, &["checkout", "-b", "feat/callee", &base_branch]);
        let oid_20 = make_commit(
            root,
            "src/callee.rs",
            "pub fn core_helper() -> i32 { 2 }\n",
            "pr20",
        );
        git_in(root, &["checkout", &base_branch]);

        let cache_dir = tempfile::tempdir().unwrap();
        let coord = PrCoordinator::with_cache_dir(
            root.to_path_buf(),
            cache_dir.path().to_path_buf(),
            10 * 1024 * 1024,
        );

        let prs = vec![
            GhOrderPr {
                number: 10,
                title: "Caller".into(),
                head_ref_name: "feat/caller".into(),
                base_ref_name: base_branch.clone(),
                head_ref_oid: oid_10,
                is_draft: false,
                url: "https://github.com/o/r/pull/10".into(),
            },
            GhOrderPr {
                number: 20,
                title: "Callee".into(),
                head_ref_name: "feat/callee".into(),
                base_ref_name: base_branch,
                head_ref_oid: oid_20,
                is_draft: false,
                url: "https://github.com/o/r/pull/20".into(),
            },
        ];

        let r1 = order_prs_with_coordinator(
            root,
            "origin",
            prs.clone(),
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(!r1.from_cache);

        let r2 = order_prs_with_coordinator(
            root,
            "origin",
            prs.clone(),
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(r2.from_cache, "second call must serve from cache");

        // Advance the live DevMap store to generation 2 without touching any JSON exports.
        let canon = root.canonicalize().unwrap();
        let db = crate::codeintel::devmap_db_path(&canon.to_string_lossy());
        let root_str = canon.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (2, 2.0, ?1, ?2, ?3)",
            (
                &base_sha,
                r#"{"total_files":2,"total_symbols":2,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root_str,
            ),
        )
        .unwrap();
        drop(conn);
        let store = devmap_store::Store::open(&db).unwrap();
        let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
        let csr_path = devmap_store::Store::csr_sidecar_path(&db);
        edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
        drop(store);

        let r3 = order_prs_with_coordinator(
            root,
            "origin",
            prs,
            2,
            false,
            &coord,
            |_staging, _rname, _num| Err("unexpected network fetch".into()),
        );
        assert!(
            !r3.from_cache,
            "advancing live DevMap store generation must invalidate cached PrOrderReport"
        );
    }

    #[test]
    fn repo_map_symmetric_subsystem_neighbors_produce_advisory_warning_without_cycles() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "api/handler.rs", "pub fn handle() {}\n", "base api");
        make_commit(root, "core/engine.rs", "pub fn run() {}\n", "base core");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "pr-10", &base_branch]);
        let oid_10 = make_commit(
            root,
            "api/handler.rs",
            "pub fn handle() { /* 10 */ }\n",
            "pr10",
        );

        git_in(root, &["checkout", "-b", "pr-20", &base_branch]);
        let oid_20 = make_commit(
            root,
            "core/engine.rs",
            "pub fn run() { /* 20 */ }\n",
            "pr20",
        );
        git_in(root, &["checkout", &base_branch]);

        // Write ONLY repo_map.json with symmetric neighbors (api <-> core).
        let rm_path = crate::devmap::repo_map_path(root);
        fs::create_dir_all(rm_path.parent().unwrap()).unwrap();
        fs::write(
            &rm_path,
            serde_json::to_string(&json!({
                "subsystems": [
                    {
                        "area": "api",
                        "entry_points": ["api/handler.rs"],
                        "neighbors": ["core"]
                    },
                    {
                        "area": "core",
                        "entry_points": ["core/engine.rs"],
                        "neighbors": ["api"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let candidates = vec![
            OrderCandidate {
                number: 10,
                title: "API change".into(),
                head_ref: "pr-10".into(),
                base_ref: base_branch.clone(),
                head_oid: oid_10,
                base_oid: None,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["api/handler.rs".into()],
                fetch_error: None,
            },
            OrderCandidate {
                number: 20,
                title: "Core change".into(),
                head_ref: "pr-20".into(),
                base_ref: base_branch,
                head_oid: oid_20,
                base_oid: None,
                url: String::new(),
                is_draft: false,
                changed_files: vec!["core/engine.rs".into()],
                fetch_error: None,
            },
        ];

        let report = compute_pr_order_report(
            root,
            candidates,
            2,
            false,
            MAX_MERGE_PAIRS,
            ORDER_TOTAL_BUDGET,
        );

        assert!(report.ok);
        assert!(report.devmap_available);
        assert!(
            report.cycles.is_empty(),
            "symmetric repo_map.json neighbors must not produce false dependency cycles: {:?}",
            report.cycles
        );
        let ordered_nums: Vec<u64> = report.order.iter().map(|e| e.number).collect();
        assert_eq!(ordered_nums, vec![10, 20]);
        assert!(
            report.order.iter().all(|e| !e.in_cycle),
            "no PR should be marked in_cycle for symmetric repo_map.json neighbors"
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("symmetric") && w.contains("repo_map")),
            "expected advisory warning about symmetric repo_map neighbors, got: {:?}",
            report.warnings
        );
    }
}
