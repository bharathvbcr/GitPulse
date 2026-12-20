//! Shared N-by-N DevMap merge-queue planner across DevCouncil and Waylode.
//!
//! Computes each target's dirty node bitmap once per planning call via
//! [`crate::stacked::collect_target_dirty_nodes`], evaluates layered blast radius via
//! [`crate::engine::StoreQueryEngine::impact_layered_many`], builds an N-by-N semantic +
//! optional external (`git merge-tree`) conflict matrix, scores merge risk deterministically,
//! sorts targets lowest-risk-first with topological tie-breaking, and partitions targets into
//! zero-conflict compatible landing batches.
//!
//! Fail-closed: when the CSR sidecar is missing or the base revision cannot be resolved,
//! returns `status = "degraded"`, `verified = false`, and `has_conflicts = None` so callers
//! fall back safely to `git merge-tree` and FIFO ordering.

use crate::engine::StoreQueryEngine;
use crate::model::{IndexState, RecoveryAction, SourceFreshness};
use crate::overlay::{
    compare_dirty_bitmaps_with_csr_and_deltas, CsrDigestLookup, RoaringBitmap, SemanticSymbolLink,
    SemanticSymbolRef, TargetConflictDelta, DEFAULT_SEMANTIC_CONFLICTS_LIMIT,
    MAX_SEMANTIC_CONFLICTS_LIMIT,
};
use crate::semantic_conflict::{
    analyze_pair_semantic_interference, collect_target_semantic_summary, semantic_conflict_mode,
    SemanticConflictMode, SemanticInterferenceFinding, TargetSemanticSummary,
};
use crate::stacked::{collect_target_dirty_nodes, run_git_checked, verify_store_matches_base_sha};
use anyhow::Result;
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
pub const DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT: usize = DEFAULT_SEMANTIC_CONFLICTS_LIMIT;

const BLAST_IMPACT_TOKEN_BUDGET: u32 = 4_000;
const BLAST_IMPACT_MIN_CONFIDENCE: f32 = 0.5;
const BLAST_IMPACT_MAX_DEPTH: usize = 3;
const MAX_BLAST_SEEDS_PER_TARGET: usize = 64;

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
    /// Optional explicit hot-file paths per target (keyed by target identifier).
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
    #[serde(default)]
    pub dependency_direction: Option<String>,
    /// Experimental static interference findings when `DEVMAP_EXP_SEMANTIC_CONFLICT` is enabled.
    /// Omitted when the flag is unset or no static interference findings were recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub semantic_interference_findings: Vec<SemanticInterferenceFinding>,
}

/// Per-target merge risk breakdown and placement in the recommended queue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueueTargetRisk {
    pub target: String,
    #[serde(default)]
    pub merge_base: Option<String>,
    pub risk_score: u64,
    /// `"low"`, `"medium"`, or `"high"`.
    pub risk_tier: String,
    pub blast_radius: usize,
    pub conflict_degree: usize,
    pub touched_symbols: usize,
    pub hot_file_overlap: usize,
    /// 0-based index in `compatible_batches`.
    pub batch_index: usize,
    /// 1-based rank in `recommended_order` (1 = lowest risk, land first).
    pub rank: usize,
}

/// One zero-conflict compatible batch of targets that can be verified and landed together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompatibleBatch {
    pub batch_index: usize,
    pub targets: Vec<String>,
    pub max_risk_score: u64,
    pub total_risk_score: u64,
}

/// Full N-by-N merge-queue plan returned by [`plan_merge_queue`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeQueuePlanReport {
    #[serde(default)]
    pub index_state: IndexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
    #[serde(default)]
    pub source_freshness: SourceFreshness,
    /// `"clean"`, `"conflicts"`, or `"degraded"`.
    pub status: String,
    /// `true` only when the CSR graph and base revision were verified without degradation.
    pub verified: bool,
    pub csr_graph_available: bool,
    pub csr_generation: Option<u64>,
    pub base_head_sha: Option<String>,
    pub degraded_reason: Option<String>,
    #[serde(default)]
    pub diagnostic_note: Option<String>,
    /// `Some(true)` on conflicts, `Some(false)` when clean, `None` when degraded.
    pub has_conflicts: Option<bool>,
    pub targets_requested: usize,
    pub targets_analyzed: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub targets: Vec<MergeQueueTargetRisk>,
    #[serde(default)]
    pub recommended_order: Vec<String>,
    #[serde(default)]
    pub conflict_matrix: Vec<MergeQueueConflictEdge>,
    #[serde(default)]
    pub compatible_batches: Vec<CompatibleBatch>,
    /// Experimental static semantic-conflict analyzer status when `DEVMAP_EXP_SEMANTIC_CONFLICT`
    /// is enabled (`"active:hybrid"`, `"active:callgraph"`, `"active:alias"`, or
    /// `"degraded_timeout"`). Omitted when the flag is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental_semantic_conflict_status: Option<String>,
}

impl MergeQueuePlanReport {
    pub fn degraded(
        targets: &[String],
        base_head_sha: Option<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            index_state: IndexState::Ready,
            recovery_action: None,
            source_freshness: SourceFreshness::default(),
            status: "degraded".to_string(),
            verified: false,
            csr_graph_available: false,
            csr_generation: None,
            base_head_sha,
            degraded_reason: Some(reason.into()),
            diagnostic_note: None,
            has_conflicts: None,
            targets_requested: targets.len(),
            targets_analyzed: 0,
            truncated: false,
            targets: Vec::new(),
            recommended_order: Vec::new(),
            conflict_matrix: Vec::new(),
            compatible_batches: Vec::new(),
            experimental_semantic_conflict_status: None,
        }
    }
}

/// Pre-collected target state for pure graph-based merge-queue planning.
#[derive(Debug, Clone)]
pub struct PrecollectedMergeTarget {
    pub target: String,
    pub merge_base: Option<String>,
    pub dirty: RoaringBitmap,
    pub node_symbols: HashMap<u32, SemanticSymbolRef>,
    pub delta: TargetConflictDelta,
    pub touched_files: BTreeSet<String>,
    pub blast_radius: usize,
    pub truncated: bool,
}

/// Plans an N-by-N merge queue across `targets` (branches, commits, or worktree paths).
///
/// Computes each target's dirty node bitmap once per planning call via
/// [`collect_target_dirty_nodes`] and its layered blast radius via
/// [`StoreQueryEngine::impact_layered_many`], then builds the N-by-N conflict matrix,
/// scores risk, orders lowest-risk-first with topological tie-breaking, and partitions
/// targets into compatible zero-conflict batches.
pub fn plan_merge_queue(
    repo_root: &Path,
    store: &Store,
    targets: &[String],
    opts: &MergeQueuePlanOptions,
) -> Result<MergeQueuePlanReport> {
    StoreQueryEngine::new(store).merge_queue_plan(repo_root, targets, opts)
}

pub(crate) fn plan_merge_queue_inner(
    engine: &StoreQueryEngine<'_>,
    repo_root: &Path,
    targets: &[String],
    opts: &MergeQueuePlanOptions,
) -> Result<MergeQueuePlanReport> {
    let store = engine.store();
    let started = Instant::now();
    let budget = if opts.budget_ms == 0 {
        Duration::from_millis(DEFAULT_MERGE_QUEUE_BUDGET_MS)
    } else {
        Duration::from_millis(opts.budget_ms)
    };
    let deadline = started.checked_add(budget).unwrap_or(started);

    let explicit_base = opts
        .base_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let indexed_head = store
        .latest_generation_head_sha()
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());
    let current_head = run_git_checked(repo_root, &["rev-parse", "HEAD"])
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_drifted = explicit_base.is_none()
        && matches!(
            (indexed_head.as_deref(), current_head.as_deref()),
            (Some(indexed), Some(current)) if indexed != current
        );
    let candidate_base = explicit_base.or(indexed_head).or(current_head);
    let has_built_generation = store.latest_generation_id().ok().flatten().is_some();

    let apply_head_drift = |report: &mut MergeQueuePlanReport| {
        if head_drifted {
            report.index_state = IndexState::Stale;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
            report.verified = false;
        }
    };

    if targets.is_empty() {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            candidate_base,
            "merge-queue planner requires at least one target",
        );
        apply_head_drift(&mut report);
        return Ok(report);
    }

    let Some(csr_reader) = store.open_latest_csr_sidecar().ok().flatten() else {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            candidate_base,
            "CSR graph sidecar unavailable; rebuild index with `devmap build` to enable merge-queue planning",
        );
        if has_built_generation {
            report.index_state = IndexState::Degraded;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
        }
        return Ok(report);
    };

    let Some(raw_base) = candidate_base else {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            None,
            "base revision could not be resolved for merge-queue planning",
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };

    let verify_base_spec = format!("{raw_base}^{{commit}}");
    let Ok(resolved_base_bytes) =
        run_git_checked(repo_root, &["rev-parse", "--verify", &verify_base_spec])
    else {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            None,
            format!("base revision '{raw_base}' could not be resolved for merge-queue planning"),
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };
    let Some(base_sha) = String::from_utf8(resolved_base_bytes)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            None,
            format!("base revision '{raw_base}' resolved to an invalid commit SHA"),
        );
        apply_head_drift(&mut report);
        return Ok(report);
    };

    if let Err(reason) = verify_store_matches_base_sha(store, &base_sha) {
        let mut report = MergeQueuePlanReport::degraded(targets, Some(base_sha), reason);
        // A built store indexed at another commit cannot answer for this base:
        // stamp it Stale with the rebuild command, like the HEAD-drift path.
        if has_built_generation {
            report.index_state = IndexState::Stale;
            report.recovery_action = Some(engine.index_recovery_action_for(repo_root));
        }
        apply_head_drift(&mut report);
        return Ok(report);
    }

    // Deduplicate while preserving deterministic caller order, capped at max_targets.
    let cap = opts.max_targets.clamp(1, MAX_MERGE_QUEUE_TARGETS);
    let mut unique_targets: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in targets {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            unique_targets.push(trimmed.to_string());
        }
    }
    if unique_targets.is_empty() {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            Some(base_sha),
            "merge-queue planner requires at least one non-empty target",
        );
        apply_head_drift(&mut report);
        return Ok(report);
    }

    let mut truncated = unique_targets.len() > cap;
    if truncated {
        unique_targets.truncate(cap);
    }

    let lookup = CsrDigestLookup::from_reader(&csr_reader);
    let mut precollected: Vec<PrecollectedMergeTarget> = Vec::with_capacity(unique_targets.len());

    for target in &unique_targets {
        if Instant::now() >= deadline {
            truncated = true;
            break;
        }
        let col = match collect_target_dirty_nodes(repo_root, store, &lookup, &base_sha, target) {
            Ok(col) => col,
            Err(err) => {
                let mut report = MergeQueuePlanReport::degraded(
                    targets,
                    Some(base_sha),
                    format!("failed to collect dirty nodes for target '{target}': {err}"),
                );
                apply_head_drift(&mut report);
                return Ok(report);
            }
        };

        // Compute layered blast radius once per target using `impact_layered_many`.
        let seeds = collect_blast_seeds(&col.node_symbols, &col.touched_files);
        let blast_radius = if seeds.is_empty() {
            0
        } else {
            match engine.impact_layered_many(
                &seeds,
                BLAST_IMPACT_TOKEN_BUDGET,
                BLAST_IMPACT_MIN_CONFIDENCE,
                BLAST_IMPACT_MAX_DEPTH,
            ) {
                Ok(layered) => layered.blast_radius.total_impacted as usize,
                Err(_) => 0,
            }
        };

        if col.truncated {
            truncated = true;
        }
        precollected.push(PrecollectedMergeTarget {
            target: target.clone(),
            merge_base: Some(col.merge_base_sha),
            dirty: col.dirty,
            node_symbols: col.node_symbols,
            delta: col.delta,
            touched_files: col.touched_files,
            blast_radius,
            truncated: col.truncated,
        });
    }

    if precollected.is_empty() {
        let mut report = MergeQueuePlanReport::degraded(
            targets,
            Some(base_sha),
            "merge-queue planner wall-clock budget expired before analyzing any target",
        );
        apply_head_drift(&mut report);
        return Ok(report);
    }

    #[cfg(feature = "parse")]
    let diagnostic_note: Option<String> = None;
    #[cfg(not(feature = "parse"))]
    let diagnostic_note: Option<String> = Some(
        "devmap-query built without `parse` feature; using base CSR graph and path-level add/add conflict detection only"
            .to_string(),
    );

    let sem_mode = semantic_conflict_mode();
    let mut sem_timed_out = false;
    let mut sem_files_capped = false;
    let mut sem_bytes_capped = false;
    let mut sem_skipped_files: usize = 0;
    let mut sem_parse_unavailable = false;
    let semantic_summaries: Option<Vec<TargetSemanticSummary>> = if sem_mode.is_enabled() {
        let mut sums = Vec::with_capacity(precollected.len());
        for t in &precollected {
            let sum = collect_target_semantic_summary(repo_root, t, deadline);
            if sum.timed_out {
                sem_timed_out = true;
                truncated = true;
            }
            if sum.files_capped {
                sem_files_capped = true;
            }
            if sum.bytes_capped {
                sem_bytes_capped = true;
            }
            sem_skipped_files = sem_skipped_files.saturating_add(sum.skipped_files.len());
            if sum.parse_unavailable {
                sem_parse_unavailable = true;
            }
            sums.push(sum);
        }
        Some(sums)
    } else {
        None
    };

    let mut report = plan_merge_queue_from_targets_with_experiments(
        &precollected,
        &csr_reader,
        Some(base_sha),
        opts,
        diagnostic_note,
        sem_mode,
        semantic_summaries.as_deref(),
        Some(deadline),
    );
    report.targets_requested = targets.len();
    report.truncated = report.truncated || truncated;
    if !sem_mode.is_enabled() {
        report.experimental_semantic_conflict_status = Some("off".to_string());
    } else if sem_parse_unavailable {
        report.status = "degraded".to_string();
        report.verified = false;
        report.has_conflicts = None;
        report.experimental_semantic_conflict_status = Some("degraded_no_parse".to_string());
        report.degraded_reason = Some(
            "devmap-query built without `parse` feature; AST semantic conflict analysis unavailable (fail-closed)"
                .to_string(),
        );
    } else if sem_timed_out {
        report.experimental_semantic_conflict_status = Some("degraded_timeout".to_string());
    } else if sem_files_capped || sem_bytes_capped {
        report.status = "degraded".to_string();
        report.verified = false;
        report.has_conflicts = None;
        report.experimental_semantic_conflict_status = Some("degraded_capped".to_string());
        report.degraded_reason = Some(format_semantic_cap_reason(
            sem_files_capped,
            sem_bytes_capped,
            sem_skipped_files,
        ));
    }
    if report.truncated && report.degraded_reason.is_none() {
        // Fail-closed: a truncated plan cannot claim full verification.
        report.status = "degraded".to_string();
        report.verified = false;
        report.has_conflicts = None;
        report.degraded_reason = Some(format!(
            "merge-queue plan truncated ({} of {} targets analyzed within cap/budget)",
            report.targets_analyzed, report.targets_requested
        ));
    }
    apply_head_drift(&mut report);
    Ok(report)
}

fn collect_blast_seeds(
    node_symbols: &HashMap<u32, SemanticSymbolRef>,
    touched_files: &BTreeSet<String>,
) -> Vec<String> {
    let mut seeds: BTreeSet<String> = BTreeSet::new();
    for sym in node_symbols.values() {
        if !sym.qualified_name.is_empty() {
            seeds.insert(sym.qualified_name.clone());
        }
        if !sym.file_path.is_empty() {
            seeds.insert(sym.file_path.clone());
        }
        if seeds.len() >= MAX_BLAST_SEEDS_PER_TARGET {
            break;
        }
    }
    for path in touched_files {
        if seeds.len() >= MAX_BLAST_SEEDS_PER_TARGET {
            break;
        }
        seeds.insert(path.clone());
    }
    seeds.into_iter().take(MAX_BLAST_SEEDS_PER_TARGET).collect()
}

/// Pure N-by-N merge-queue planner over pre-collected target dirty bitmaps and a shared
/// [`CsrGraphReader`]. Deterministic across runs and platforms.
pub fn plan_merge_queue_from_targets(
    targets: &[PrecollectedMergeTarget],
    csr: &CsrGraphReader,
    base_head_sha: Option<String>,
    opts: &MergeQueuePlanOptions,
    diagnostic_note: Option<String>,
) -> MergeQueuePlanReport {
    plan_merge_queue_from_targets_with_experiments(
        targets,
        csr,
        base_head_sha,
        opts,
        diagnostic_note,
        SemanticConflictMode::Off,
        None,
        None,
    )
}

/// Pure N-by-N merge-queue planner with the optional static semantic-conflict
/// experiment (`DEVMAP_EXP_SEMANTIC_CONFLICT`). When the experiment is disabled,
/// output is byte-identical to [`plan_merge_queue_from_targets`].
#[allow(clippy::too_many_arguments)]
pub fn plan_merge_queue_from_targets_with_experiments(
    targets: &[PrecollectedMergeTarget],
    csr: &CsrGraphReader,
    base_head_sha: Option<String>,
    opts: &MergeQueuePlanOptions,
    diagnostic_note: Option<String>,
    semantic_mode: SemanticConflictMode,
    semantic_summaries: Option<&[TargetSemanticSummary]>,
    deadline: Option<Instant>,
) -> MergeQueuePlanReport {
    let n = targets.len();
    let cap = opts.limit.clamp(1, MAX_SEMANTIC_CONFLICTS_LIMIT);

    // Map external conflict pairs (e.g. `git merge-tree`) by canonical unordered index pair.
    let index_by_name: HashMap<&str, usize> = targets
        .iter()
        .enumerate()
        .map(|(i, t)| (t.target.as_str(), i))
        .collect();
    let mut external_by_pair: HashMap<(usize, usize), BTreeSet<String>> = HashMap::new();
    for ext in &opts.external_conflicts {
        if let (Some(&ia), Some(&ib)) = (
            index_by_name.get(ext.target_a.as_str()),
            index_by_name.get(ext.target_b.as_str()),
        ) {
            if ia != ib {
                let key = if ia < ib { (ia, ib) } else { (ib, ia) };
                let entry = external_by_pair.entry(key).or_default();
                for p in &ext.paths {
                    entry.insert(p.clone());
                }
            }
        }
    }

    // Track hot files: files explicitly marked in `opts.hot_files` OR touched by 2+ targets.
    let mut file_touch_counts: HashMap<&str, usize> = HashMap::new();
    for t in targets {
        for f in &t.touched_files {
            *file_touch_counts.entry(f.as_str()).or_insert(0) += 1;
        }
        for f in &t.delta.added_files {
            if !t.touched_files.contains(f) {
                *file_touch_counts.entry(f.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut explicit_hot: BTreeSet<&str> = BTreeSet::new();
    for files in opts.hot_files.values() {
        for f in files {
            if !f.trim().is_empty() {
                explicit_hot.insert(f.trim());
            }
        }
    }

    // Build N-by-N conflict matrix and directed 1-hop dependency hints.
    let mut conflict_matrix: Vec<MergeQueueConflictEdge> = Vec::new();
    let mut conflict_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    // Directed edges: `prereq -> dependent` (callee lands before caller).
    let mut topo_edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut any_truncated = targets.iter().any(|t| t.truncated);
    let mut sem_timed_out = false;
    let effective_deadline = deadline
        .unwrap_or_else(|| Instant::now() + Duration::from_millis(DEFAULT_MERGE_QUEUE_BUDGET_MS));

    for i in 0..n {
        for j in (i + 1)..n {
            let a = &targets[i];
            let b = &targets[j];
            let pair_report = compare_dirty_bitmaps_with_csr_and_deltas(
                &a.target,
                &b.target,
                base_head_sha.clone(),
                a.merge_base.clone(),
                b.merge_base.clone(),
                &a.dirty,
                &a.node_symbols,
                &a.delta,
                &b.dirty,
                &b.node_symbols,
                &b.delta,
                csr,
                cap,
                a.truncated || b.truncated,
                None,
            );

            let added_collisions: Vec<String> = a
                .delta
                .added_files
                .intersection(&b.delta.added_files)
                .cloned()
                .collect();
            let path_add_add_count = added_collisions.len();
            let direct_symbol_count = pair_report
                .direct_dirty_node_overlap
                .saturating_sub(path_add_add_count);
            let caller_callee_count = pair_report.caller_callee_linked_nodes;

            let ext_paths = external_by_pair.get(&(i, j));
            let has_merge_tree_conflict = ext_paths.is_some();

            let semantic_interference_findings = if semantic_mode.is_enabled() {
                if let Some(sums) = semantic_summaries {
                    if let (Some(sum_a), Some(sum_b)) = (sums.get(i), sums.get(j)) {
                        let pair_sem = analyze_pair_semantic_interference(
                            a,
                            sum_a,
                            b,
                            sum_b,
                            csr,
                            semantic_mode,
                            cap,
                            effective_deadline,
                        );
                        if pair_sem.timed_out {
                            sem_timed_out = true;
                            any_truncated = true;
                        }
                        pair_sem.findings
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            let has_semantic_interference = !semantic_interference_findings.is_empty();

            if direct_symbol_count == 0
                && path_add_add_count == 0
                && caller_callee_count == 0
                && !has_merge_tree_conflict
                && !has_semantic_interference
            {
                continue;
            }

            let direction = detect_1hop_direction(a, b, csr);
            match direction.as_deref() {
                Some("a_calls_b") => {
                    // b is callee, a is caller => land b before a on tie.
                    topo_edges[j].insert(i);
                }
                Some("b_calls_a") => {
                    // a is callee, b is caller => land a before b on tie.
                    topo_edges[i].insert(j);
                }
                _ => {}
            }

            let relation = if direct_symbol_count > 0 {
                "same_csr_node"
            } else if path_add_add_count > 0 {
                "path_add_add_collision"
            } else if caller_callee_count > 0 {
                "caller_callee_1hop"
            } else if has_merge_tree_conflict {
                "git_merge_tree"
            } else {
                "semantic_interference"
            };

            conflict_adj[i].insert(j);
            conflict_adj[j].insert(i);

            let direct_symbols: Vec<SemanticSymbolRef> = pair_report
                .direct_symbols
                .into_iter()
                .filter(|s| !added_collisions.contains(&s.file_path))
                .take(cap)
                .collect();
            let merge_tree_paths: Vec<String> = ext_paths
                .map(|set| set.iter().take(cap).cloned().collect())
                .unwrap_or_default();

            conflict_matrix.push(MergeQueueConflictEdge {
                target_a: a.target.clone(),
                target_b: b.target.clone(),
                relation: relation.to_string(),
                direct_symbol_overlap: direct_symbol_count,
                path_add_add_collisions: path_add_add_count,
                caller_callee_links: caller_callee_count,
                git_merge_tree_conflict: has_merge_tree_conflict,
                direct_symbols,
                added_path_collisions: added_collisions.into_iter().take(cap).collect(),
                caller_callee_edges: pair_report.caller_callee_links,
                merge_tree_paths,
                dependency_direction: direction,
                semantic_interference_findings,
            });
            if pair_report.truncated {
                any_truncated = true;
            }
        }
    }

    // Compute deterministic topological rank (Kahn's algorithm; cycles break deterministically).
    let topo_rank = compute_topological_ranks(n, &topo_edges, targets);

    // Score each target deterministically.
    struct ScoredTarget {
        idx: usize,
        risk_score: u64,
        risk_tier: String,
        blast_radius: usize,
        conflict_degree: usize,
        touched_symbols: usize,
        hot_file_overlap: usize,
        topo_rank: usize,
    }

    let mut scored: Vec<ScoredTarget> = Vec::with_capacity(n);
    for (idx, t) in targets.iter().enumerate() {
        let conflict_degree = conflict_adj[idx].len();
        let touched_symbols = t.dirty.len() + t.delta.delta_symbols.len();
        let mut hot_overlap = 0usize;
        for f in &t.touched_files {
            if file_touch_counts.get(f.as_str()).copied().unwrap_or(0) > 1
                || explicit_hot.contains(f.as_str())
            {
                hot_overlap += 1;
            }
        }
        if let Some(target_hots) = opts.hot_files.get(&t.target) {
            for f in target_hots {
                if !t.touched_files.contains(f) && !f.trim().is_empty() {
                    hot_overlap += 1;
                }
            }
        }

        let risk_score = (t.blast_radius as u64)
            .saturating_mul(10)
            .saturating_add((conflict_degree as u64).saturating_mul(25))
            .saturating_add((touched_symbols as u64).saturating_mul(3))
            .saturating_add((hot_overlap as u64).saturating_mul(15));

        let risk_tier = if risk_score >= 80 || conflict_degree >= 2 {
            "high"
        } else if risk_score >= 20 || conflict_degree == 1 {
            "medium"
        } else {
            "low"
        }
        .to_string();

        scored.push(ScoredTarget {
            idx,
            risk_score,
            risk_tier,
            blast_radius: t.blast_radius,
            conflict_degree,
            touched_symbols,
            hot_file_overlap: hot_overlap,
            topo_rank: topo_rank[idx],
        });
    }

    // Deterministic lowest-risk-first sort with topological tie-breaking.
    scored.sort_by(|a, b| {
        a.risk_score
            .cmp(&b.risk_score)
            .then_with(|| a.conflict_degree.cmp(&b.conflict_degree))
            .then_with(|| a.topo_rank.cmp(&b.topo_rank))
            .then_with(|| targets[a.idx].target.cmp(&targets[b.idx].target))
    });

    // Deterministic greedy independent-set partitioning into compatible batches.
    let mut batch_members: Vec<Vec<usize>> = Vec::new();
    let mut assigned_batch: Vec<usize> = vec![0; n];
    for item in &scored {
        let mut placed = None;
        for (b_idx, members) in batch_members.iter_mut().enumerate() {
            let compatible = members.iter().all(|m| !conflict_adj[item.idx].contains(m));
            if compatible {
                members.push(item.idx);
                placed = Some(b_idx);
                break;
            }
        }
        let b_idx = match placed {
            Some(b) => b,
            None => {
                let next = batch_members.len();
                batch_members.push(vec![item.idx]);
                next
            }
        };
        assigned_batch[item.idx] = b_idx;
    }

    let risk_by_idx: HashMap<usize, u64> = scored.iter().map(|s| (s.idx, s.risk_score)).collect();
    let compatible_batches: Vec<CompatibleBatch> = batch_members
        .into_iter()
        .enumerate()
        .map(|(batch_index, members)| {
            let max_risk_score = members
                .iter()
                .filter_map(|i| risk_by_idx.get(i).copied())
                .max()
                .unwrap_or(0);
            let total_risk_score = members
                .iter()
                .filter_map(|i| risk_by_idx.get(i).copied())
                .fold(0u64, u64::saturating_add);
            let batch_targets = members
                .into_iter()
                .map(|i| targets[i].target.clone())
                .collect();
            CompatibleBatch {
                batch_index,
                targets: batch_targets,
                max_risk_score,
                total_risk_score,
            }
        })
        .collect();

    let recommended_order: Vec<String> = scored
        .iter()
        .map(|s| targets[s.idx].target.clone())
        .collect();

    let target_risks: Vec<MergeQueueTargetRisk> = scored
        .into_iter()
        .enumerate()
        .map(|(pos, s)| MergeQueueTargetRisk {
            target: targets[s.idx].target.clone(),
            merge_base: targets[s.idx].merge_base.clone(),
            risk_score: s.risk_score,
            risk_tier: s.risk_tier,
            blast_radius: s.blast_radius,
            conflict_degree: s.conflict_degree,
            touched_symbols: s.touched_symbols,
            hot_file_overlap: s.hot_file_overlap,
            batch_index: assigned_batch[s.idx],
            rank: pos + 1,
        })
        .collect();

    let any_parse_unavailable = semantic_mode.is_enabled()
        && semantic_summaries.is_some_and(|sums| sums.iter().any(|s| s.parse_unavailable));
    let any_files_capped = semantic_mode.is_enabled()
        && semantic_summaries.is_some_and(|sums| sums.iter().any(|s| s.files_capped));
    let any_bytes_capped = semantic_mode.is_enabled()
        && semantic_summaries.is_some_and(|sums| sums.iter().any(|s| s.bytes_capped));
    let total_skipped_files: usize = semantic_summaries
        .map(|sums| sums.iter().map(|s| s.skipped_files.len()).sum())
        .unwrap_or(0);

    let has_conflicts = !conflict_matrix.is_empty();
    let (
        status,
        verified,
        reported_has_conflicts,
        degraded_reason,
        experimental_semantic_conflict_status,
    ) = if !semantic_mode.is_enabled() {
        (
            if has_conflicts { "conflicts" } else { "clean" }.to_string(),
            true,
            Some(has_conflicts),
            None,
            None,
        )
    } else if any_parse_unavailable {
        (
                "degraded".to_string(),
                false,
                None,
                Some(
                    "devmap-query built without `parse` feature; AST semantic conflict analysis unavailable (fail-closed)"
                        .to_string(),
                ),
                Some("degraded_no_parse".to_string()),
            )
    } else if sem_timed_out {
        (
            "degraded".to_string(),
            false,
            None,
            Some("semantic interference analysis exceeded wall-clock budget".to_string()),
            Some("degraded_timeout".to_string()),
        )
    } else if any_files_capped || any_bytes_capped {
        (
            "degraded".to_string(),
            false,
            None,
            Some(format_semantic_cap_reason(
                any_files_capped,
                any_bytes_capped,
                total_skipped_files,
            )),
            Some("degraded_capped".to_string()),
        )
    } else {
        (
            if has_conflicts { "conflicts" } else { "clean" }.to_string(),
            true,
            Some(has_conflicts),
            None,
            Some(format!("active:{}", semantic_mode.as_str())),
        )
    };

    MergeQueuePlanReport {
        index_state: IndexState::Ready,
        recovery_action: None,
        source_freshness: SourceFreshness::default(),
        status,
        verified,
        csr_graph_available: true,
        csr_generation: Some(csr.generation()),
        base_head_sha,
        degraded_reason,
        diagnostic_note,
        has_conflicts: reported_has_conflicts,
        targets_requested: n,
        targets_analyzed: n,
        truncated: any_truncated,
        targets: target_risks,
        recommended_order,
        conflict_matrix,
        compatible_batches,
        experimental_semantic_conflict_status,
    }
}

fn format_semantic_cap_reason(
    files_capped: bool,
    bytes_capped: bool,
    skipped_files: usize,
) -> String {
    let mut caps = Vec::new();
    if files_capped {
        caps.push(format!(
            "MAX_SEMANTIC_FILES_PER_TARGET ({})",
            crate::semantic_conflict::MAX_SEMANTIC_FILES_PER_TARGET
        ));
    }
    if bytes_capped {
        caps.push(format!(
            "MAX_SEMANTIC_FILE_BYTES ({} bytes)",
            crate::semantic_conflict::MAX_SEMANTIC_FILE_BYTES
        ));
    }
    format!(
        "semantic conflict analysis capped by {} ({} file(s) skipped; fail-closed)",
        caps.join(" and "),
        skipped_files
    )
}

fn detect_1hop_direction(
    a: &PrecollectedMergeTarget,
    b: &PrecollectedMergeTarget,
    csr: &CsrGraphReader,
) -> Option<String> {
    let mut a_calls_b = false;
    let mut b_calls_a = false;

    if !a.dirty.is_empty() && !b.dirty.is_empty() {
        for u in a.dirty.to_vec() {
            for &target in csr.outgoing_edges(u) {
                if target != u && b.dirty.contains(target) {
                    a_calls_b = true;
                    break;
                }
            }
            if a_calls_b {
                break;
            }
        }
        for v in b.dirty.to_vec() {
            for &target in csr.outgoing_edges(v) {
                if target != v && a.dirty.contains(target) {
                    b_calls_a = true;
                    break;
                }
            }
            if b_calls_a {
                break;
            }
        }
    }

    match (a_calls_b, b_calls_a) {
        (true, true) => Some("bidirectional".to_string()),
        (true, false) => Some("a_calls_b".to_string()),
        (false, true) => Some("b_calls_a".to_string()),
        (false, false) => None,
    }
}

fn compute_topological_ranks(
    n: usize,
    edges: &[BTreeSet<usize>],
    targets: &[PrecollectedMergeTarget],
) -> Vec<usize> {
    let mut indegree = vec![0usize; n];
    for outs in edges {
        for &v in outs {
            indegree[v] += 1;
        }
    }

    let mut ready: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    ready.sort_by(|&a, &b| targets[a].target.cmp(&targets[b].target));
    let mut queue: VecDeque<usize> = ready.into_iter().collect();
    let mut order: Vec<usize> = Vec::with_capacity(n);

    while let Some(u) = queue.pop_front() {
        order.push(u);
        let mut newly_ready = Vec::new();
        for &v in &edges[u] {
            indegree[v] = indegree[v].saturating_sub(1);
            if indegree[v] == 0 {
                newly_ready.push(v);
            }
        }
        if !newly_ready.is_empty() {
            newly_ready.sort_by(|&a, &b| targets[a].target.cmp(&targets[b].target));
            for v in newly_ready {
                queue.push_back(v);
            }
        }
    }

    // Any nodes in a cycle are appended in deterministic lexical order.
    if order.len() < n {
        let mut placed = vec![false; n];
        for &u in &order {
            placed[u] = true;
        }
        let mut rest: Vec<usize> = (0..n).filter(|&i| !placed[i]).collect();
        rest.sort_by(|&a, &b| targets[a].target.cmp(&targets[b].target));
        order.extend(rest);
    }

    let mut rank = vec![0usize; n];
    for (pos, node) in order.into_iter().enumerate() {
        rank[node] = pos;
    }
    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_store::{CsrGraphWriter, CsrNodeRecord};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch_path(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "devmap-merge-queue-test-{tag}-{}-{id}",
            std::process::id()
        ))
    }

    fn build_csr(node_count: u32, edges: &[(u32, u32)]) -> CsrGraphReader {
        let mut builder = CsrGraphWriter::new(1);
        for i in 0..node_count {
            builder.add_node(CsrNodeRecord {
                node_id: i,
                file_path_hash: (i as u64) + 100,
                name_hash: (i as u64) + 1000,
                ..Default::default()
            });
        }
        for &(src, dst) in edges {
            builder.add_edge(src, dst, 0);
        }
        CsrGraphReader::from_bytes(builder.build().expect("build CSR"))
            .expect("open CSR from bytes")
    }

    fn make_target(
        name: &str,
        nodes: &[u32],
        files: &[&str],
        added: &[&str],
        blast_radius: usize,
    ) -> PrecollectedMergeTarget {
        let mut dirty = RoaringBitmap::new();
        let mut node_symbols = HashMap::new();
        for &n in nodes {
            dirty.insert(n);
            node_symbols.insert(
                n,
                SemanticSymbolRef {
                    file_path: format!("src/mod_{n}.rs"),
                    qualified_name: format!("mod_{n}::sym_{n}"),
                },
            );
        }
        let mut delta = TargetConflictDelta::default();
        for &a in added {
            delta.added_files.insert(a.to_string());
        }
        let touched_files = files.iter().map(|s| (*s).to_string()).collect();
        PrecollectedMergeTarget {
            target: name.to_string(),
            merge_base: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
            dirty,
            node_symbols,
            delta,
            touched_files,
            blast_radius,
            truncated: false,
        }
    }

    #[test]
    fn matrix_classifies_direct_add_add_1hop_and_merge_tree_and_partitions_cleanly() {
        // Node 2 calls Node 3 (1-hop edge).
        let csr = build_csr(8, &[(2, 3)]);
        let targets = vec![
            // t_direct_a & t_direct_b share node 0 (direct symbol overlap)
            make_target("t_direct_a", &[0], &["src/a.rs"], &[], 5),
            make_target("t_direct_b", &[0], &["src/a.rs"], &[], 2),
            // t_add_a & t_add_b both add src/new.rs (path add-add collision)
            make_target("t_add_a", &[1], &["src/new.rs"], &["src/new.rs"], 1),
            make_target("t_add_b", &[4], &["src/new.rs"], &["src/new.rs"], 1),
            // t_caller touches node 2, t_callee touches node 3 (1-hop caller-callee)
            make_target("t_caller", &[2], &["src/caller.rs"], &[], 1),
            make_target("t_callee", &[3], &["src/callee.rs"], &[], 1),
            // t_clean is completely disjoint
            make_target("t_clean", &[5], &["src/clean.rs"], &[], 0),
        ];

        let opts = MergeQueuePlanOptions {
            external_conflicts: vec![ExternalConflictPair {
                target_a: "t_clean".to_string(),
                target_b: "t_direct_a".to_string(),
                source: "git_merge_tree".to_string(),
                paths: vec!["Cargo.lock".to_string()],
            }],
            ..Default::default()
        };

        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert_eq!(report.status, "conflicts");
        assert!(report.verified);
        assert_eq!(report.has_conflicts, Some(true));
        assert_eq!(report.targets_analyzed, 7);

        // Verify all 4 conflict categories are classified.
        assert!(report
            .conflict_matrix
            .iter()
            .any(|e| { e.relation == "same_csr_node" && e.direct_symbol_overlap > 0 }));
        assert!(report
            .conflict_matrix
            .iter()
            .any(|e| { e.relation == "path_add_add_collision" && e.path_add_add_collisions == 1 }));
        assert!(report.conflict_matrix.iter().any(|e| {
            e.relation == "caller_callee_1hop"
                && e.caller_callee_links > 0
                && e.dependency_direction.as_deref() == Some("a_calls_b")
        }));
        assert!(report
            .conflict_matrix
            .iter()
            .any(|e| { e.relation == "git_merge_tree" && e.git_merge_tree_conflict }));

        // Verify topological tie-breaking: t_callee and t_caller have identical risk scores,
        // so t_callee (callee) must rank ahead of t_caller (caller).
        let pos_callee = report
            .recommended_order
            .iter()
            .position(|t| t == "t_callee")
            .unwrap();
        let pos_caller = report
            .recommended_order
            .iter()
            .position(|t| t == "t_caller")
            .unwrap();
        assert!(
            pos_callee < pos_caller,
            "callee must precede caller on equal risk: {:?}",
            report.recommended_order
        );

        // Verify zero-conflict invariant within every compatible batch.
        let conflict_pairs: BTreeSet<(String, String)> = report
            .conflict_matrix
            .iter()
            .flat_map(|e| {
                [
                    (e.target_a.clone(), e.target_b.clone()),
                    (e.target_b.clone(), e.target_a.clone()),
                ]
            })
            .collect();
        for batch in &report.compatible_batches {
            for (i, a) in batch.targets.iter().enumerate() {
                for b in &batch.targets[i + 1..] {
                    assert!(
                        !conflict_pairs.contains(&(a.clone(), b.clone())),
                        "batch {} contains conflicting pair ({a}, {b})",
                        batch.batch_index
                    );
                }
            }
        }
    }

    #[test]
    fn handles_32_targets_deterministically_with_zero_conflict_batches() {
        // 32 targets where pairs (0,1), (2,3), ... (30,31) conflict directly.
        let csr = build_csr(32, &[]);
        let targets: Vec<PrecollectedMergeTarget> = (0..32u32)
            .map(|i| {
                let shared_node = i / 2;
                let file = format!("src/group_{shared_node}.rs");
                make_target(
                    &format!("lane-{i:02}"),
                    &[shared_node],
                    &[file.as_str()],
                    &[],
                    (i % 4) as usize,
                )
            })
            .collect();

        let opts = MergeQueuePlanOptions::default();
        let r1 = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);
        let r2 = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert_eq!(r1, r2, "planner must be strictly deterministic");
        assert_eq!(r1.targets_analyzed, 32);
        assert_eq!(r1.conflict_matrix.len(), 16);
        assert_eq!(r1.compatible_batches.len(), 2);
        assert_eq!(r1.compatible_batches[0].targets.len(), 16);
        assert_eq!(r1.compatible_batches[1].targets.len(), 16);
        // Risk scores must be non-decreasing across recommended_order.
        for w in r1.targets.windows(2) {
            assert!(w[0].risk_score <= w[1].risk_score);
        }
    }

    #[test]
    fn missing_csr_sidecar_returns_degraded_never_clean() {
        let db_path = scratch_path("no-csr").with_extension("sqlite");
        let store = Store::open(&db_path).expect("open store");
        let report = plan_merge_queue(
            &std::env::temp_dir(),
            &store,
            &["main".to_string(), "feature".to_string()],
            &MergeQueuePlanOptions::default(),
        )
        .expect("plan_merge_queue");
        let _ = std::fs::remove_file(&db_path);

        assert_eq!(report.status, "degraded");
        assert!(!report.verified);
        assert!(!report.csr_graph_available);
        assert_eq!(report.has_conflicts, None);
        assert!(report.degraded_reason.is_some());
        assert_eq!(report.index_state, IndexState::Unbuilt);
        assert!(report.recovery_action.is_some());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn merge_queue_plan_index_health_unbuilt_degraded_and_head_drift() {
        use std::process::Command;

        let root = scratch_path("mq-health-states");
        let anchor = root.join("anchor");
        std::fs::create_dir_all(anchor.join("src")).unwrap();
        std::fs::write(anchor.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&anchor)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);

        let head_sha = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&anchor)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        let db = anchor.join(".devmap").join("devmap.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();

        // 1. Unbuilt store -> IndexState::Unbuilt, recovery_action, verified == false.
        let unbuilt_store = Store::open(&db).unwrap();
        let unbuilt = plan_merge_queue(
            &anchor,
            &unbuilt_store,
            &["main".to_string()],
            &MergeQueuePlanOptions::default(),
        )
        .unwrap();
        assert_eq!(unbuilt.index_state, IndexState::Unbuilt);
        assert!(!unbuilt.verified);
        assert!(
            unbuilt
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "unbuilt store must attach recovery_action: {unbuilt:?}"
        );
        drop(unbuilt_store);

        // Build index at initial commit.
        let build_store = Store::open(&db).unwrap();
        build_store
            .bind_repo_root(&anchor.canonicalize().unwrap())
            .unwrap();
        let exts = vec![devmap_extract::extract_file(
            "src/lib.rs",
            &std::fs::read_to_string(anchor.join("src/lib.rs")).unwrap(),
        )];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).unwrap();
        let analysis = devmap_analyze::analyze(&exts, &res);
        build_store
            .save_generation_with_metadata(
                &exts,
                &res,
                &analysis,
                devmap_store::GenerationWriteOpts::default(),
                &head_sha,
            )
            .unwrap();
        let _ = build_store.write_latest_csr_sidecar().unwrap();
        drop(build_store);

        // 2. HEAD advances past the indexed commit with base_ref omitted ->
        //    IndexState::Stale, verified == false, recovery_action.
        run_git(&["commit", "--allow-empty", "-m", "advance head"]);
        let stale_store = Store::open(&db).unwrap();
        let stale = plan_merge_queue(
            &anchor,
            &stale_store,
            &["main".to_string()],
            &MergeQueuePlanOptions::default(),
        )
        .unwrap();
        assert_eq!(
            stale.index_state,
            IndexState::Stale,
            "HEAD drift with omitted base_ref must stamp IndexState::Stale: {stale:?}"
        );
        assert!(!stale.verified);
        assert!(
            stale
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "stale HEAD drift must attach recovery_action: {stale:?}"
        );
        drop(stale_store);

        // 3. Built store with missing/unreadable CSR sidecar ->
        //    IndexState::Degraded, verified == false, recovery_action.
        let degraded_store = Store::open_read_only(&db).unwrap();
        let _ = std::fs::remove_file(Store::csr_sidecar_path(&db));
        let raw = rusqlite::Connection::open(&db).unwrap();
        raw.execute("DELETE FROM generation_edge_snapshots", [])
            .unwrap();
        raw.execute("DROP VIEW generation_edges", []).unwrap();
        drop(raw);
        let degraded = plan_merge_queue(
            &anchor,
            &degraded_store,
            &["main".to_string()],
            &MergeQueuePlanOptions {
                base_ref: Some("main".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            degraded.index_state,
            IndexState::Degraded,
            "built store with missing CSR sidecar must stamp IndexState::Degraded: {degraded:?}"
        );
        assert!(!degraded.verified);
        assert!(
            degraded
                .recovery_action
                .as_ref()
                .is_some_and(|r| !r.command.is_empty()),
            "degraded CSR sidecar must attach recovery_action: {degraded:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_plan_omits_experimental_fields_and_preserves_heuristic_scores() {
        let csr = build_csr(4, &[(0, 1)]);
        let targets = vec![
            make_target("low", &[2], &["src/low.rs"], &[], 1),
            make_target("high", &[0], &["src/high.rs"], &[], 10),
        ];
        let opts = MergeQueuePlanOptions::default();

        let default_report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);
        let json = serde_json::to_string(&default_report).expect("serialize default report");
        assert!(
            !json.contains("experimental_risk_status"),
            "default JSON must omit experimental_risk_status"
        );
        assert!(
            !json.contains("experimental_risk_bps"),
            "default JSON must omit experimental_risk_bps"
        );
        assert!(
            !json.contains("experimental_top_features"),
            "default JSON must omit experimental_top_features"
        );
        // Heuristic: low => 1*10 + 0*25 + 1*3 + 0*15 = 13; high => 10*10 + 0*25 + 1*3 + 0*15 = 103
        assert_eq!(default_report.targets[0].target, "low");
        assert_eq!(default_report.targets[0].risk_score, 13);
        assert_eq!(default_report.targets[1].target, "high");
        assert_eq!(default_report.targets[1].risk_score, 103);
    }

    #[cfg(feature = "parse")]
    fn run_git_ok(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "DevMap Test")
            .env("GIT_AUTHOR_EMAIL", "test@devmap.local")
            .env("GIT_COMMITTER_NAME", "DevMap Test")
            .env("GIT_COMMITTER_EMAIL", "test@devmap.local")
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .expect("utf8")
            .trim()
            .to_string()
    }

    #[cfg(feature = "parse")]
    fn index_git_tree_at_head(repo: &Path, rels: &[&str]) -> (PathBuf, String) {
        let db_path = repo.join(".devmap").join("devmap.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = Store::open(&db_path).unwrap();
        let canon = repo.canonicalize().unwrap();
        store.bind_repo_root(&canon).unwrap();
        let exts: Vec<_> = rels
            .iter()
            .map(|rel| {
                devmap_extract::extract_file(rel, &std::fs::read_to_string(repo.join(rel)).unwrap())
            })
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).unwrap();
        let analysis = devmap_analyze::analyze(&exts, &res);
        let head_sha = run_git_ok(repo, &["rev-parse", "HEAD"]);
        store
            .save_generation_with_metadata(
                &exts,
                &res,
                &analysis,
                devmap_store::GenerationWriteOpts::default(),
                &head_sha,
            )
            .unwrap();
        let _ = store.write_latest_csr_sidecar().unwrap();
        (db_path, head_sha)
    }

    #[cfg(feature = "parse")]
    #[test]
    fn mismatched_head_indexed_store_returns_degraded_unverified() {
        let repo = scratch_path("base-sha-mismatch");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    let x = 1;
    x + 1
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        std::fs::write(repo.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let base_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // PR-A prepends code shifting byte offsets and edits alpha().
        run_git_ok(&repo, &["checkout", "-b", "pr-a"]);
        let pr_a_src = format!(
            "pub fn spacer() -> i32 {{\n    let pad = 10;\n    pad * 2\n}}\n\n{}",
            base_src.replace("let x = 1;", "let x = 10;")
        );
        std::fs::write(repo.join("src/shared.rs"), pr_a_src).unwrap();
        run_git_ok(&repo, &["commit", "-am", "pr-a"]);
        let head_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // PR-B edits alpha() relative to base.
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "pr-b"]);
        std::fs::write(
            repo.join("src/shared.rs"),
            base_src.replace("let x = 1;", "let x = 99;"),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "pr-b"]);
        let sib_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Build DevMap store + CSR sidecar at PR-A head commit (mismatched vs base_sha).
        run_git_ok(&repo, &["checkout", &head_sha]);
        let (db_path, indexed_sha) = index_git_tree_at_head(&repo, &["src/shared.rs"]);
        assert_eq!(indexed_sha, head_sha);

        let store = Store::open(&db_path).unwrap();
        let report = plan_merge_queue(
            &repo,
            &store,
            &[head_sha.clone(), sib_sha],
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha.clone()),
                ..Default::default()
            },
        )
        .expect("plan_merge_queue");
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(
            report.status, "degraded",
            "mismatched store must degrade: {report:?}"
        );
        assert!(
            !report.verified,
            "mismatched store must never report verified"
        );
        assert_eq!(report.has_conflicts, None);
        assert_eq!(report.base_head_sha.as_deref(), Some(base_sha.as_str()));
        let reason = report
            .degraded_reason
            .as_deref()
            .expect("degraded_reason must be populated");
        assert!(
            reason.contains(&head_sha) && reason.contains(&base_sha),
            "degraded_reason must name both indexed commit ({head_sha}) and base commit ({base_sha}): {reason}"
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn base_indexed_store_returns_verified_plan_with_accurate_symbol_conflicts() {
        let repo = scratch_path("base-sha-verified");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let base_src = "\
pub fn alpha() -> i32 {
    let x = 1;
    x + 1
}

pub fn beta() -> i32 {
    let y = 2;
    y + 2
}
";
        std::fs::write(repo.join("src/shared.rs"), base_src).unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/shared.rs"]);

        // PR-A expands alpha() body (shifting beta() byte offsets on its branch) without touching beta().
        run_git_ok(&repo, &["checkout", "-b", "pr-a"]);
        let pr_a_src = base_src.replace(
            "    let x = 1;\n    x + 1",
            "    let pad_a = 100;\n    let pad_b = 200;\n    let pad_c = pad_a + pad_b;\n    let x = 10;\n    x + pad_c",
        );
        std::fs::write(repo.join("src/shared.rs"), pr_a_src).unwrap();
        run_git_ok(&repo, &["commit", "-am", "pr-a"]);
        let pr_a_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // PR-B also edits alpha() from base -> direct symbol conflict with PR-A.
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "pr-b"]);
        std::fs::write(
            repo.join("src/shared.rs"),
            base_src.replace("let x = 1;", "let x = 99;"),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "pr-b"]);
        let pr_b_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // PR-C edits only beta() -> disjoint from PR-A and PR-B.
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "pr-c"]);
        std::fs::write(
            repo.join("src/shared.rs"),
            base_src.replace("let y = 2;", "let y = 200;"),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "pr-c"]);
        let pr_c_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        let store = Store::open(&db_path).unwrap();
        let report = plan_merge_queue(
            &repo,
            &store,
            &[pr_a_sha.clone(), pr_b_sha.clone(), pr_c_sha.clone()],
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha.clone()),
                ..Default::default()
            },
        )
        .expect("plan_merge_queue");
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(report.status, "conflicts", "expected conflicts: {report:?}");
        assert!(report.verified, "base-indexed store must be verified");
        assert!(report.csr_graph_available);
        assert_eq!(report.has_conflicts, Some(true));
        assert_eq!(report.base_head_sha.as_deref(), Some(base_sha.as_str()));
        assert_eq!(report.targets_analyzed, 3);
        assert!(
            report.conflict_matrix.iter().any(|edge| {
                ((edge.target_a == pr_a_sha && edge.target_b == pr_b_sha)
                    || (edge.target_a == pr_b_sha && edge.target_b == pr_a_sha))
                    && edge.direct_symbol_overlap > 0
                    && edge
                        .direct_symbols
                        .iter()
                        .any(|sym| sym.qualified_name.contains("alpha"))
            }),
            "expected direct conflict on alpha between PR-A and PR-B: {:?}",
            report.conflict_matrix
        );
        assert!(
            !report
                .conflict_matrix
                .iter()
                .any(|edge| edge.target_a == pr_c_sha || edge.target_b == pr_c_sha),
            "disjoint PR-C editing beta must not conflict: {:?}",
            report.conflict_matrix
        );
    }

    #[test]
    fn semantic_conflict_off_is_byte_identical_to_default_planner() {
        let csr = build_csr(4, &[(0, 1), (1, 2)]);
        let targets = vec![
            make_target("left", &[0], &["src/a.rs"], &[], 1),
            make_target("right", &[2], &["src/b.rs"], &[], 1),
        ];
        let opts = MergeQueuePlanOptions::default();
        let baseline = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);
        let with_off = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Off,
            None,
            None,
        );
        assert_eq!(
            serde_json::to_string(&baseline).unwrap(),
            serde_json::to_string(&with_off).unwrap()
        );
        assert!(with_off.experimental_semantic_conflict_status.is_none());
        assert_eq!(with_off.status, "clean");
    }

    #[test]
    fn semantic_conflict_hybrid_detects_2hop_and_fails_closed_on_expired_deadline() {
        let csr = build_csr(4, &[(0, 1), (1, 2)]);
        let targets = vec![
            make_target("left", &[0], &["src/a.rs"], &[], 1),
            make_target("right", &[2], &["src/b.rs"], &[], 1),
        ];
        let sums = vec![
            TargetSemanticSummary {
                target: "left".to_string(),
                ..Default::default()
            },
            TargetSemanticSummary {
                target: "right".to_string(),
                ..Default::default()
            },
        ];
        let opts = MergeQueuePlanOptions::default();

        let hybrid = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Hybrid,
            Some(&sums),
            Some(Instant::now() + Duration::from_secs(5)),
        );
        assert_eq!(hybrid.status, "conflicts");
        assert_eq!(
            hybrid.experimental_semantic_conflict_status.as_deref(),
            Some("active:hybrid")
        );
        assert_eq!(hybrid.conflict_matrix.len(), 1);
        assert_eq!(hybrid.conflict_matrix[0].relation, "semantic_interference");
        assert!(!hybrid.conflict_matrix[0]
            .semantic_interference_findings
            .is_empty());

        // Expired deadline marks truncated + degraded_timeout so caller fails closed.
        let expired = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Hybrid,
            Some(&sums),
            Some(Instant::now() - Duration::from_millis(1)),
        );
        assert!(expired.truncated);
        assert_eq!(
            expired.experimental_semantic_conflict_status.as_deref(),
            Some("degraded_timeout")
        );
    }

    #[test]
    fn semantic_conflict_caps_and_no_parse_fail_closed_with_degraded_reason() {
        let csr = build_csr(2, &[]);
        let targets = vec![
            make_target("left", &[0], &["src/a.rs"], &[], 1),
            make_target("right", &[1], &["src/b.rs"], &[], 1),
        ];
        let opts = MergeQueuePlanOptions::default();

        // 1. Files cap exceeded
        let files_capped_sums = vec![
            TargetSemanticSummary {
                target: "left".to_string(),
                files_capped: true,
                skipped_files: vec!["src/f65.rs".to_string()],
                ..Default::default()
            },
            TargetSemanticSummary {
                target: "right".to_string(),
                ..Default::default()
            },
        ];
        let files_res = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Hybrid,
            Some(&files_capped_sums),
            Some(Instant::now() + Duration::from_secs(5)),
        );
        assert_eq!(files_res.status, "degraded");
        assert!(!files_res.verified);
        assert_eq!(files_res.has_conflicts, None);
        assert_eq!(
            files_res.experimental_semantic_conflict_status.as_deref(),
            Some("degraded_capped")
        );
        assert!(
            files_res
                .degraded_reason
                .as_deref()
                .unwrap_or("")
                .contains("MAX_SEMANTIC_FILES_PER_TARGET"),
            "degraded_reason must name MAX_SEMANTIC_FILES_PER_TARGET: {:?}",
            files_res.degraded_reason
        );

        // 2. Bytes cap exceeded
        let bytes_capped_sums = vec![
            TargetSemanticSummary {
                target: "left".to_string(),
                bytes_capped: true,
                skipped_files: vec!["src/generated.rs".to_string()],
                ..Default::default()
            },
            TargetSemanticSummary {
                target: "right".to_string(),
                ..Default::default()
            },
        ];
        let bytes_res = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Hybrid,
            Some(&bytes_capped_sums),
            Some(Instant::now() + Duration::from_secs(5)),
        );
        assert_eq!(bytes_res.status, "degraded");
        assert!(!bytes_res.verified);
        assert_eq!(bytes_res.has_conflicts, None);
        assert!(
            bytes_res
                .degraded_reason
                .as_deref()
                .unwrap_or("")
                .contains("MAX_SEMANTIC_FILE_BYTES"),
            "degraded_reason must name MAX_SEMANTIC_FILE_BYTES: {:?}",
            bytes_res.degraded_reason
        );

        // 3. Built without `parse` feature
        let no_parse_sums = vec![
            TargetSemanticSummary {
                target: "left".to_string(),
                parse_unavailable: true,
                ..Default::default()
            },
            TargetSemanticSummary {
                target: "right".to_string(),
                parse_unavailable: true,
                ..Default::default()
            },
        ];
        let no_parse_res = plan_merge_queue_from_targets_with_experiments(
            &targets,
            &csr,
            None,
            &opts,
            None,
            SemanticConflictMode::Hybrid,
            Some(&no_parse_sums),
            Some(Instant::now() + Duration::from_secs(5)),
        );
        assert_eq!(no_parse_res.status, "degraded");
        assert!(!no_parse_res.verified);
        assert_eq!(no_parse_res.has_conflicts, None);
        assert_eq!(
            no_parse_res
                .experimental_semantic_conflict_status
                .as_deref(),
            Some("degraded_no_parse")
        );
        assert!(
            no_parse_res
                .degraded_reason
                .as_deref()
                .unwrap_or("")
                .contains("parse"),
            "degraded_reason must explain missing parse feature: {:?}",
            no_parse_res.degraded_reason
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn plan_merge_queue_detects_signature_drift_by_default_across_languages() {
        let fixtures: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
            (
                "py",
                "pkg/tax.py",
                "def compute_tax(amount: int) -> int:\n    return amount // 10\n",
                "def compute_tax(amount: int, rate_bps: int) -> int:\n    return amount * rate_bps // 10000\n",
                "pkg/checkout.py",
                "from pkg.tax import compute_tax\n\ndef checkout(total: int) -> int:\n    return total\n",
                "from pkg.tax import compute_tax\n\ndef checkout(total: int) -> int:\n    return total + compute_tax(total)\n",
            ),
            (
                "java",
                "src/billing/Tax.java",
                "package billing;\npublic class Tax {\n    public static int computeTax(int amount) {\n        return amount / 10;\n    }\n}\n",
                "package billing;\npublic class Tax {\n    public static int computeTax(int amount, int rateBps) {\n        return amount * rateBps / 10000;\n    }\n}\n",
                "src/billing/Checkout.java",
                "package billing;\npublic class Checkout {\n    public int total(int amt) {\n        return amt;\n    }\n}\n",
                "package billing;\npublic class Checkout {\n    public int total(int amt) {\n        return amt + Tax.computeTax(amt);\n    }\n}\n",
            ),
            (
                "rs",
                "src/tax.rs",
                "pub fn compute_tax(amount: i64) -> i64 {\n    amount / 10\n}\n",
                "pub fn compute_tax(amount: i64, rate_bps: i64) -> i64 {\n    amount * rate_bps / 10000\n}\n",
                "src/checkout.rs",
                "pub fn checkout(total: i64) -> i64 {\n    total\n}\n",
                "pub fn checkout(total: i64) -> i64 {\n    total + compute_tax(total)\n}\n",
            ),
            (
                "go",
                "pkg/billing/tax.go",
                "package billing\nfunc ComputeTax(amount int) int {\n    return amount / 10\n}\n",
                "package billing\nfunc ComputeTax(amount int, rateBps int) int {\n    return amount * rateBps / 10000\n}\n",
                "pkg/billing/checkout.go",
                "package billing\nfunc Checkout(total int) int {\n    return total\n}\n",
                "package billing\nfunc Checkout(total int) int {\n    return total + ComputeTax(total)\n}\n",
            ),
            (
                "ts",
                "src/billing/tax.ts",
                "export function computeTax(amount: number): number {\n  return amount / 10;\n}\n",
                "export function computeTax(amount: number, rateBps: number): number {\n  return (amount * rateBps) / 10000;\n}\n",
                "src/billing/checkout.ts",
                "import { computeTax } from './tax';\nexport function checkout(total: number): number {\n  return total;\n}\n",
                "import { computeTax } from './tax';\nexport function checkout(total: number): number {\n  return total + computeTax(total);\n}\n",
            ),
        ];

        for &(label, lib_path, base_lib, drifted_lib, caller_path, base_caller, new_caller) in
            fixtures
        {
            let repo = scratch_path(&format!("mq-default-ast-{label}"));
            std::fs::create_dir_all(repo.join(lib_path).parent().unwrap()).unwrap();
            std::fs::create_dir_all(repo.join(caller_path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(lib_path), base_lib).unwrap();
            std::fs::write(repo.join(caller_path), base_caller).unwrap();
            run_git_ok(&repo, &["init", "-b", "main"]);
            run_git_ok(&repo, &["add", "."]);
            run_git_ok(&repo, &["commit", "-m", "base"]);
            let (db_path, base_sha) = index_git_tree_at_head(&repo, &[lib_path, caller_path]);

            run_git_ok(&repo, &["checkout", "-b", "branch-drift"]);
            std::fs::write(repo.join(lib_path), drifted_lib).unwrap();
            run_git_ok(&repo, &["commit", "-am", "drift"]);
            let drift_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            run_git_ok(&repo, &["checkout", "-b", "branch-caller"]);
            std::fs::write(repo.join(caller_path), new_caller).unwrap();
            run_git_ok(&repo, &["commit", "-am", "caller"]);
            let caller_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            let store = Store::open(&db_path).unwrap();
            let report = plan_merge_queue(
                &repo,
                &store,
                &[drift_sha.clone(), caller_sha.clone()],
                &MergeQueuePlanOptions {
                    base_ref: Some(base_sha.clone()),
                    ..Default::default()
                },
            )
            .expect("plan_merge_queue");
            let _ = std::fs::remove_dir_all(&repo);

            assert!(
                report.verified,
                "[{label}] expected verified report: {report:?}"
            );
            assert_eq!(
                report.status, "conflicts",
                "[{label}] expected conflicts: {report:?}"
            );
            assert_eq!(
                report.compatible_batches.len(),
                2,
                "[{label}] incompatible branches must be separated into 2 batches: {:?}",
                report.compatible_batches
            );
            assert!(
                report.conflict_matrix.iter().any(|edge| {
                    edge.semantic_interference_findings.iter().any(|f| {
                        f.kind == crate::semantic_conflict::SemanticInterferenceKind::SignatureContractDrift
                    })
                }),
                "[{label}] expected SignatureContractDrift finding: {:?}",
                report.conflict_matrix
            );
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn plan_merge_queue_degrades_when_branch_exceeds_file_or_byte_cap() {
        // 1. Exceed MAX_SEMANTIC_FILE_BYTES (256 KiB)
        {
            let repo = scratch_path("mq-bytes-cap");
            std::fs::create_dir_all(repo.join("src")).unwrap();
            std::fs::write(repo.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
            std::fs::write(repo.join("src/b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();
            run_git_ok(&repo, &["init", "-b", "main"]);
            run_git_ok(&repo, &["add", "."]);
            run_git_ok(&repo, &["commit", "-m", "base"]);
            let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/a.rs", "src/b.rs"]);

            run_git_ok(&repo, &["checkout", "-b", "big-file"]);
            let big = format!(
                "pub fn a() -> i32 {{ 10 }}\n// {}\n",
                "x".repeat(crate::semantic_conflict::MAX_SEMANTIC_FILE_BYTES + 1024)
            );
            std::fs::write(repo.join("src/a.rs"), big).unwrap();
            run_git_ok(&repo, &["commit", "-am", "big"]);
            let big_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            run_git_ok(&repo, &["checkout", "-b", "small-file"]);
            std::fs::write(repo.join("src/b.rs"), "pub fn b() -> i32 { 20 }\n").unwrap();
            run_git_ok(&repo, &["commit", "-am", "small"]);
            let small_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            let store = Store::open(&db_path).unwrap();
            let report = plan_merge_queue(
                &repo,
                &store,
                &[big_sha, small_sha],
                &MergeQueuePlanOptions {
                    base_ref: Some(base_sha),
                    ..Default::default()
                },
            )
            .expect("plan_merge_queue");
            let _ = std::fs::remove_dir_all(&repo);

            assert_eq!(report.status, "degraded");
            assert!(!report.verified);
            assert_eq!(report.has_conflicts, None);
            assert!(
                report
                    .degraded_reason
                    .as_deref()
                    .unwrap_or("")
                    .contains("MAX_SEMANTIC_FILE_BYTES"),
                "expected MAX_SEMANTIC_FILE_BYTES in degraded_reason: {:?}",
                report.degraded_reason
            );
        }

        // 2. Exceed MAX_SEMANTIC_FILES_PER_TARGET (64)
        {
            let repo = scratch_path("mq-files-cap");
            std::fs::create_dir_all(repo.join("src")).unwrap();
            std::fs::write(repo.join("src/base.rs"), "pub fn base() -> i32 { 1 }\n").unwrap();
            run_git_ok(&repo, &["init", "-b", "main"]);
            run_git_ok(&repo, &["add", "."]);
            run_git_ok(&repo, &["commit", "-m", "base"]);
            let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/base.rs"]);

            run_git_ok(&repo, &["checkout", "-b", "many-files"]);
            for i in 0..=crate::semantic_conflict::MAX_SEMANTIC_FILES_PER_TARGET {
                std::fs::write(
                    repo.join(format!("src/f{i:03}.rs")),
                    format!("pub fn f{i}() -> i32 {{ {i} }}\n"),
                )
                .unwrap();
            }
            run_git_ok(&repo, &["add", "src"]);
            run_git_ok(&repo, &["commit", "-m", "many"]);
            let many_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            run_git_ok(&repo, &["checkout", "-b", "one-file"]);
            std::fs::write(repo.join("src/base.rs"), "pub fn base() -> i32 { 2 }\n").unwrap();
            run_git_ok(&repo, &["commit", "-am", "one"]);
            let one_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

            run_git_ok(&repo, &["checkout", &base_sha]);
            let store = Store::open(&db_path).unwrap();
            let report = plan_merge_queue(
                &repo,
                &store,
                &[many_sha, one_sha],
                &MergeQueuePlanOptions {
                    base_ref: Some(base_sha),
                    ..Default::default()
                },
            )
            .expect("plan_merge_queue");
            let _ = std::fs::remove_dir_all(&repo);

            assert_eq!(report.status, "degraded");
            assert!(!report.verified);
            assert_eq!(report.has_conflicts, None);
            assert!(
                report
                    .degraded_reason
                    .as_deref()
                    .unwrap_or("")
                    .contains("MAX_SEMANTIC_FILES_PER_TARGET"),
                "expected MAX_SEMANTIC_FILES_PER_TARGET in degraded_reason: {:?}",
                report.degraded_reason
            );
        }
    }
}
