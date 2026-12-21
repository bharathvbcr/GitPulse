//! Shared N-by-N DevMap merge-queue planner across DevCouncil and Waylode.
//!
//! Computes each target's dirty node bitmap once per planning call via
//! [`crate::stacked::collect_target_dirty_nodes`], evaluates layered blast radius via
//! [`crate::engine::StoreQueryEngine::impact_layered_many`], builds an N-by-N semantic +
//! optional external (`git merge-tree`) conflict matrix, scores merge risk deterministically,
//! enforces hard topological prerequisite ordering (with lowest-risk-first priority among
//! independent targets), and partitions targets into zero-conflict compatible landing batches.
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
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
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
    /// When `true` (default), execute a single quarantined
    /// `git merge-tree --write-tree --name-only --no-messages --stdin` pass over
    /// all commit-resolvable target pairs and merge textual conflicts into the
    /// N-by-N conflict matrix.
    #[serde(default = "default_include_merge_tree")]
    pub include_merge_tree: bool,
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

fn default_include_merge_tree() -> bool {
    true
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
            include_merge_tree: true,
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
    plan_merge_queue_inner_with_git_program(engine, repo_root, targets, opts, OsStr::new("git"))
}

pub(crate) fn plan_merge_queue_inner_with_git_program(
    engine: &StoreQueryEngine<'_>,
    repo_root: &Path,
    targets: &[String],
    opts: &MergeQueuePlanOptions,
    merge_tree_git_program: &OsStr,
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
    let mut resolved_commits: Vec<Option<String>> = Vec::with_capacity(unique_targets.len());
    let mut skipped_worktree_targets: Vec<String> = Vec::new();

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
        if col.commit_sha.is_none() {
            skipped_worktree_targets.push(target.clone());
        }
        resolved_commits.push(col.commit_sha);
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

    let mut notes: Vec<String> = Vec::new();
    #[cfg(not(feature = "parse"))]
    notes.push(
        "devmap-query built without `parse` feature; using base CSR graph and path-level add/add conflict detection only"
            .to_string(),
    );

    let mut merged_opts = opts.clone();
    if opts.include_merge_tree {
        if !skipped_worktree_targets.is_empty() {
            notes.push(format!(
                "native git merge-tree skipped local worktree target(s) without a commit SHA: {}",
                skipped_worktree_targets.join(", ")
            ));
        }
        let mut commit_pairs: Vec<(usize, usize, &str, &str)> = Vec::new();
        for (i, commit_a) in resolved_commits.iter().enumerate() {
            let Some(sha_a) = commit_a.as_deref() else {
                continue;
            };
            for (j, commit_b) in resolved_commits.iter().enumerate().skip(i + 1) {
                let Some(sha_b) = commit_b.as_deref() else {
                    continue;
                };
                commit_pairs.push((i, j, sha_a, sha_b));
            }
        }
        if !commit_pairs.is_empty() {
            match run_native_git_merge_tree_with_program(
                merge_tree_git_program,
                repo_root,
                &precollected,
                &commit_pairs,
                deadline,
            ) {
                Ok(native_conflicts) => {
                    merged_opts.external_conflicts.extend(native_conflicts);
                }
                Err(reason) => {
                    let mut report =
                        MergeQueuePlanReport::degraded(targets, Some(base_sha), reason);
                    report.csr_graph_available = true;
                    report.csr_generation = Some(csr_reader.generation());
                    if !notes.is_empty() {
                        report.diagnostic_note = Some(notes.join("; "));
                    }
                    apply_head_drift(&mut report);
                    return Ok(report);
                }
            }
        }
    } else {
        notes.push("native git merge-tree textual conflict checks disabled".to_string());
    }

    let diagnostic_note: Option<String> = if notes.is_empty() {
        None
    } else {
        Some(notes.join("; "))
    };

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
        &merged_opts,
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

const MERGE_TREE_STDOUT_CAP: usize = 8 * 1024 * 1024;
const MERGE_TREE_STDERR_CAP: usize = 64 * 1024;

fn is_valid_commit_hex(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_repo_rel_path(path: &str) -> bool {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\0')
        || path.contains('\r')
        || path.contains('\n')
    {
        return false;
    }
    !path.split('/').any(|seg| seg == "..")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MergeTreePairOutcome {
    has_conflict: bool,
    paths: Vec<String>,
}

/// Parses NUL-delimited stdout from `git merge-tree --write-tree --name-only --no-messages --stdin`.
///
/// Each input pair produces one record:
/// - Clean merge:     `1\0<tree_oid>\0\0`
/// - Conflict merge:  `0\0<tree_oid>\0<path1>\0<path2>\0...\0\0`
fn parse_merge_tree_stdin_output(
    stdout: &[u8],
    expected_pairs: usize,
) -> std::result::Result<Vec<MergeTreePairOutcome>, String> {
    if expected_pairs == 0 {
        return Ok(Vec::new());
    }
    if stdout.is_empty() || *stdout.last().unwrap_or(&0) != 0 {
        return Err(
            "native git merge-tree returned truncated or non-NUL-terminated output".to_string(),
        );
    }
    // Drop the trailing NUL so `split` yields exact NUL-terminated tokens.
    let tokens: Vec<&[u8]> = stdout[..stdout.len() - 1].split(|&b| b == 0).collect();
    let mut idx = 0usize;
    let mut outcomes = Vec::with_capacity(expected_pairs);

    for pair_idx in 0..expected_pairs {
        let Some(status_bytes) = tokens.get(idx) else {
            return Err(format!(
                "native git merge-tree output ended early at pair {pair_idx} of {expected_pairs}"
            ));
        };
        idx += 1;
        let has_conflict = match *status_bytes {
            b"1" => false,
            b"0" => true,
            other => {
                return Err(format!(
                    "native git merge-tree returned unexpected status token {:?} at pair {pair_idx}",
                    String::from_utf8_lossy(other)
                ));
            }
        };

        let Some(tree_bytes) = tokens.get(idx) else {
            return Err(format!(
                "native git merge-tree missing tree OID at pair {pair_idx}"
            ));
        };
        idx += 1;
        let Ok(tree_oid) = std::str::from_utf8(tree_bytes) else {
            return Err(format!(
                "native git merge-tree returned non-UTF-8 tree OID at pair {pair_idx}"
            ));
        };
        if !is_valid_commit_hex(tree_oid) {
            return Err(format!(
                "native git merge-tree returned invalid tree OID {:?} at pair {pair_idx}",
                tree_oid
            ));
        }

        let mut paths = BTreeSet::new();
        let mut terminated = false;
        while let Some(tok) = tokens.get(idx) {
            idx += 1;
            if tok.is_empty() {
                terminated = true;
                break;
            }
            if has_conflict {
                let path = String::from_utf8_lossy(tok).into_owned();
                if is_safe_repo_rel_path(&path) {
                    paths.insert(path);
                }
            }
        }
        if !terminated {
            return Err(format!(
                "native git merge-tree missing record terminator at pair {pair_idx}"
            ));
        }
        outcomes.push(MergeTreePairOutcome {
            has_conflict,
            paths: paths.into_iter().collect(),
        });
    }

    if idx != tokens.len() {
        return Err(format!(
            "native git merge-tree returned unexpected trailing tokens ({} extra)",
            tokens.len().saturating_sub(idx)
        ));
    }
    Ok(outcomes)
}

fn run_native_git_merge_tree_with_program(
    program: &OsStr,
    repo_root: &Path,
    precollected: &[PrecollectedMergeTarget],
    pairs: &[(usize, usize, &str, &str)],
    deadline: Instant,
) -> std::result::Result<Vec<ExternalConflictPair>, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(
            "native git merge-tree timed out: wall-clock budget exhausted before merge-tree check"
                .to_string(),
        );
    }

    let mut stdin_buf = String::with_capacity(pairs.len() * 84);
    for &(_, _, sha_a, sha_b) in pairs {
        if !is_valid_commit_hex(sha_a) || !is_valid_commit_hex(sha_b) {
            return Err(format!(
                "native git merge-tree refused non-commit SHA pair ({sha_a:?}, {sha_b:?})"
            ));
        }
        stdin_buf.push_str(sha_a);
        stdin_buf.push(' ');
        stdin_buf.push_str(sha_b);
        stdin_buf.push('\n');
    }

    const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let hooks_cfg = format!("core.hooksPath={NULL_DEVICE}");
    let args = [
        "-c",
        hooks_cfg.as_str(),
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.file.allow=never",
        "-c",
        "submodule.recurse=false",
        "-c",
        "core.quotePath=false",
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "--stdin",
    ];

    let mut cmd = devmap_extract::subprocess::git_with_program(program, repo_root, args)
        .map_err(|e| format!("native git merge-tree setup failed: {e}"))?;
    let bounds = devmap_extract::subprocess::Bounds {
        deadline: remaining,
        stdout_cap: MERGE_TREE_STDOUT_CAP,
        stderr_cap: MERGE_TREE_STDERR_CAP,
    };
    let captured =
        devmap_extract::subprocess::run_bounded_with_stdin(&mut cmd, stdin_buf.as_bytes(), bounds)
            .map_err(|err| match err {
                devmap_extract::subprocess::Failure::Deadline { .. } => {
                    "native git merge-tree timed out within wall-clock budget".to_string()
                }
                other => format!("native git merge-tree execution failed: {other}"),
            })?;

    if captured.stdout_truncated {
        return Err(format!(
            "native git merge-tree stdout exceeded {MERGE_TREE_STDOUT_CAP} bytes; failing closed"
        ));
    }
    if !captured.status.success() {
        let stderr = String::from_utf8_lossy(&captured.stderr);
        let stderr_trimmed = stderr.trim();
        let lower = stderr_trimmed.to_ascii_lowercase();
        if lower.contains("unknown option")
            || lower.contains("usage: git merge-tree")
            || lower.contains("not a git command")
        {
            return Err(format!(
                "native git merge-tree --stdin unsupported by local git ({}): {stderr_trimmed}",
                captured.status
            ));
        }
        return Err(format!(
            "native git merge-tree exited with {} ({stderr_trimmed})",
            captured.status
        ));
    }

    let outcomes = parse_merge_tree_stdin_output(&captured.stdout, pairs.len())?;
    let mut conflicts = Vec::new();
    for (&(ia, ib, _, _), outcome) in pairs.iter().zip(outcomes) {
        if outcome.has_conflict {
            conflicts.push(ExternalConflictPair {
                target_a: precollected[ia].target.clone(),
                target_b: precollected[ib].target.clone(),
                source: default_external_conflict_source(),
                paths: outcome.paths,
            });
        }
    }
    Ok(conflicts)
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
                    // b is callee, a is caller => b is a hard prerequisite of a.
                    topo_edges[j].insert(i);
                }
                Some("b_calls_a") => {
                    // a is callee, b is caller => a is a hard prerequisite of b.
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

    // Score each target deterministically.
    struct ScoredTarget {
        idx: usize,
        risk_score: u64,
        risk_tier: String,
        blast_radius: usize,
        conflict_degree: usize,
        touched_symbols: usize,
        hot_file_overlap: usize,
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
        });
    }

    // Hard topological prerequisite ordering via priority-queue Kahn's algorithm:
    // - A caller never sorts ahead of its callee prerequisite regardless of risk_score or conflict_degree.
    // - Independent ready targets sort by (risk_score, conflict_degree, lexical target name).
    // - Cycles resolve deterministically in lexical target order.
    let priorities: Vec<(u64, usize)> = scored
        .iter()
        .map(|s| (s.risk_score, s.conflict_degree))
        .collect();
    let topo_order = compute_priority_topological_order(n, &topo_edges, targets, &priorities);
    let mut scored_by_idx: Vec<Option<ScoredTarget>> = scored.into_iter().map(Some).collect();
    let scored: Vec<ScoredTarget> = topo_order
        .into_iter()
        .filter_map(|idx| scored_by_idx[idx].take())
        .collect();

    // Build reverse prerequisite adjacency so compatible batch assignment also
    // respects hard topological order (a caller is placed strictly after all
    // already-assigned callee prerequisites).
    let mut prereqs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, outs) in topo_edges.iter().enumerate() {
        for &v in outs {
            prereqs[v].push(u);
        }
    }

    // Deterministic greedy independent-set partitioning into compatible batches,
    // constrained to preserve hard topological prerequisite ordering across batches.
    let mut batch_members: Vec<Vec<usize>> = Vec::new();
    let mut assigned_batch: Vec<usize> = vec![0; n];
    let mut is_assigned: Vec<bool> = vec![false; n];
    for item in &scored {
        let min_batch = prereqs[item.idx]
            .iter()
            .filter(|&&u| is_assigned[u])
            .map(|&u| assigned_batch[u] + 1)
            .max()
            .unwrap_or(0);
        let mut placed = None;
        for (b_idx, members) in batch_members.iter_mut().enumerate().skip(min_batch) {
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
        is_assigned[item.idx] = true;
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

fn compute_priority_topological_order(
    n: usize,
    edges: &[BTreeSet<usize>],
    targets: &[PrecollectedMergeTarget],
    priorities: &[(u64, usize)],
) -> Vec<usize> {
    let mut indegree = vec![0usize; n];
    for outs in edges {
        for &v in outs {
            indegree[v] += 1;
        }
    }

    let key = |i: usize| {
        (
            priorities[i].0,
            priorities[i].1,
            targets[i].target.as_str(),
            i,
        )
    };
    let mut ready: BTreeSet<(u64, usize, &str, usize)> = BTreeSet::new();
    for (i, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            ready.insert(key(i));
        }
    }

    let mut placed = vec![false; n];
    let mut order: Vec<usize> = Vec::with_capacity(n);

    while order.len() < n {
        let next = if let Some((_, _, _, u)) = ready.pop_first() {
            u
        } else {
            // Remaining unplaced nodes are in or downstream of a cycle.
            // Break cycles deterministically by lexical target name, preferring
            // nodes with outgoing edges so downstream dependents still wait for
            // their cycle prerequisites.
            let mut cycle_candidates: Vec<usize> = (0..n)
                .filter(|&i| !placed[i] && !edges[i].is_empty())
                .collect();
            if cycle_candidates.is_empty() {
                cycle_candidates = (0..n).filter(|&i| !placed[i]).collect();
            }
            cycle_candidates.sort_by(|&a, &b| targets[a].target.cmp(&targets[b].target));
            cycle_candidates[0]
        };

        if placed[next] {
            continue;
        }
        placed[next] = true;
        order.push(next);

        for &v in &edges[next] {
            if placed[v] {
                continue;
            }
            indegree[v] = indegree[v].saturating_sub(1);
            if indegree[v] == 0 {
                ready.insert(key(v));
            }
        }
    }

    order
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

    #[test]
    fn parse_merge_tree_stdin_output_handles_clean_conflict_and_errors() {
        let tree_a = "1111111111111111111111111111111111111111";
        let tree_b = "2222222222222222222222222222222222222222";
        let payload = format!("1\0{tree_a}\0\00\0{tree_b}\0Cargo.toml\0README.md\0\0");
        let parsed = parse_merge_tree_stdin_output(payload.as_bytes(), 2).expect("valid parse");
        assert_eq!(parsed.len(), 2);
        assert!(!parsed[0].has_conflict);
        assert!(parsed[0].paths.is_empty());
        assert!(parsed[1].has_conflict);
        assert_eq!(parsed[1].paths, vec!["Cargo.toml", "README.md"]);

        // Truncated or mismatched pair count must error (fail-closed).
        assert!(parse_merge_tree_stdin_output(payload.as_bytes(), 3).is_err());
        assert!(parse_merge_tree_stdin_output(payload.as_bytes(), 1).is_err());
        assert!(parse_merge_tree_stdin_output(b"1\0not-a-sha\0\0", 1).is_err());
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
    fn native_git_merge_tree_detects_unindexed_file_and_sibling_vs_sibling_conflicts() {
        let repo = scratch_path("native-merge-tree-unindexed");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn base_fn() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("README.md"), "# Demo\nversion = 1\n").unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        // Primary PR edits src/lib.rs cleanly (no conflict with siblings).
        run_git_ok(&repo, &["checkout", "-b", "pr-primary"]);
        std::fs::write(repo.join("src/lib.rs"), "pub fn base_fn() -> i32 { 2 }\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "primary edits lib"]);
        let primary_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Sibling 1 edits README.md and Cargo.toml (unindexed files).
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "sib-1"]);
        std::fs::write(repo.join("README.md"), "# Demo\nversion = 2\n").unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.2.0\"\n",
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "sib1 edits docs and manifest"]);
        let sib1_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Sibling 2 edits the same lines in README.md and Cargo.toml -> textual conflict with sib-1,
        // even though neither conflicts with primary!
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "sib-2"]);
        std::fs::write(repo.join("README.md"), "# Demo\nversion = 3\n").unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.3.0\"\n",
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "sib2 edits docs and manifest"]);
        let sib2_sha = run_git_ok(&repo, &["rev-parse", "HEAD"]);
        run_git_ok(&repo, &["checkout", "main"]);

        let store = Store::open(&db_path).expect("open store");
        let targets = vec![primary_sha.clone(), sib1_sha.clone(), sib2_sha.clone()];

        // Default: include_merge_tree = true catches sibling-vs-sibling textual conflict.
        let report = plan_merge_queue(
            &repo,
            &store,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha.clone()),
                ..Default::default()
            },
        )
        .expect("plan_merge_queue");
        assert_eq!(report.status, "conflicts", "report={report:?}");
        assert!(report.verified);
        assert_eq!(report.has_conflicts, Some(true));
        let edge = report
            .conflict_matrix
            .iter()
            .find(|e| {
                (e.target_a == sib1_sha && e.target_b == sib2_sha)
                    || (e.target_a == sib2_sha && e.target_b == sib1_sha)
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected sib1<->sib2 merge-tree edge: {:?}",
                    report.conflict_matrix
                )
            });
        assert_eq!(edge.relation, "git_merge_tree");
        assert!(edge.git_merge_tree_conflict);
        assert!(edge.merge_tree_paths.contains(&"README.md".to_string()));
        assert!(edge.merge_tree_paths.contains(&"Cargo.toml".to_string()));
        // sib1 and sib2 must be in different compatible batches.
        assert_eq!(
            report.compatible_batches.len(),
            2,
            "batches={:?}",
            report.compatible_batches
        );
        for batch in &report.compatible_batches {
            assert!(
                !(batch.targets.contains(&sib1_sha) && batch.targets.contains(&sib2_sha)),
                "conflicting siblings must not share a batch: {:?}",
                report.compatible_batches
            );
        }

        // Opt-out: include_merge_tree = false skips native git merge-tree and notes it.
        let no_mt = plan_merge_queue(
            &repo,
            &store,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                include_merge_tree: false,
                ..Default::default()
            },
        )
        .expect("plan_merge_queue no_merge_tree");
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(no_mt.status, "clean", "no_mt={no_mt:?}");
        assert!(no_mt.verified);
        assert_eq!(no_mt.compatible_batches.len(), 1);
        assert!(
            no_mt
                .diagnostic_note
                .as_deref()
                .is_some_and(|n| n.contains("disabled")),
            "expected diagnostic_note recording merge-tree disabled: {:?}",
            no_mt.diagnostic_note
        );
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

    #[cfg(feature = "parse")]
    #[test]
    fn native_git_merge_tree_skips_dirty_worktree_target_with_diagnostic_note() {
        let repo = scratch_path("native-merge-tree-worktree");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        run_git_ok(&repo, &["checkout", "-b", "branch-a"]);
        std::fs::write(repo.join("README.md"), "branch-a\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "branch-a"]);
        run_git_ok(&repo, &["checkout", "main"]);

        // Create a linked dirty worktree directory target.
        let wt_dir = scratch_path("native-merge-tree-wt-dir");
        let _ = std::fs::remove_dir_all(&wt_dir);
        run_git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                wt_dir.to_str().unwrap(),
                &base_sha,
            ],
        );
        std::fs::write(wt_dir.join("README.md"), "dirty-worktree\n").unwrap();

        let store = Store::open(&db_path).expect("open store");
        let wt_str = wt_dir.to_string_lossy().into_owned();
        let report = plan_merge_queue(
            &repo,
            &store,
            &["branch-a".to_string(), wt_str.clone()],
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                ..Default::default()
            },
        )
        .expect("plan_merge_queue");

        let _ = std::fs::remove_dir_all(&wt_dir);
        let _ = std::fs::remove_dir_all(&repo);

        assert!(report.verified, "report={report:?}");
        assert!(
            report
                .diagnostic_note
                .as_deref()
                .is_some_and(|n| n.contains("skipped") && n.contains(&wt_str)),
            "expected diagnostic_note mentioning skipped worktree target: {:?}",
            report.diagnostic_note
        );
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn native_git_merge_tree_fails_closed_on_timeout_and_unsupported_git() {
        use std::os::unix::fs::PermissionsExt;

        let repo = scratch_path("native-merge-tree-degrade");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        run_git_ok(&repo, &["checkout", "-b", "br-a"]);
        std::fs::write(repo.join("src/a.txt"), "a\n").unwrap();
        run_git_ok(&repo, &["add", "src/a.txt"]);
        run_git_ok(&repo, &["commit", "-m", "a"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-b"]);
        std::fs::write(repo.join("src/b.txt"), "b\n").unwrap();
        run_git_ok(&repo, &["add", "src/b.txt"]);
        run_git_ok(&repo, &["commit", "-m", "b"]);
        run_git_ok(&repo, &["checkout", "main"]);

        let bin_dir = scratch_path("fake-git-bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        // 1. Simulated unsupported git (< 2.38, rejects --stdin).
        let unsupported_git = bin_dir.join("git-unsupported");
        std::fs::write(
            &unsupported_git,
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    version) echo \"git version 2.35.0\"; exit 0 ;;\n    config) exit 0 ;;\n  esac\ndone\necho \"error: unknown option 'stdin'\" >&2\nexit 129\n",
        )
        .unwrap();
        std::fs::set_permissions(&unsupported_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 2. Simulated slow/hanging git merge-tree that exceeds budget_ms.
        let slow_git = bin_dir.join("git-slow");
        std::fs::write(
            &slow_git,
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    version) echo \"git version 2.45.0\"; exit 0 ;;\n    config) exit 0 ;;\n  esac\ndone\nsleep 5\n",
        )
        .unwrap();
        std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = Store::open(&db_path).expect("open store");
        let engine = StoreQueryEngine::new(&store);
        let targets = vec!["br-a".to_string(), "br-b".to_string()];

        let unsupported_report = plan_merge_queue_inner_with_git_program(
            &engine,
            &repo,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha.clone()),
                ..Default::default()
            },
            unsupported_git.as_os_str(),
        )
        .expect("unsupported git plan");
        assert_eq!(unsupported_report.status, "degraded");
        assert!(!unsupported_report.verified);
        assert_eq!(unsupported_report.has_conflicts, None);
        assert!(
            unsupported_report
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("unsupported")),
            "expected unsupported degraded_reason: {:?}",
            unsupported_report.degraded_reason
        );

        let timeout_report = plan_merge_queue_inner_with_git_program(
            &engine,
            &repo,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                budget_ms: 250,
                ..Default::default()
            },
            slow_git.as_os_str(),
        )
        .expect("timeout git plan");
        let _ = std::fs::remove_dir_all(&bin_dir);
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(timeout_report.status, "degraded");
        assert!(!timeout_report.verified);
        assert_eq!(timeout_report.has_conflicts, None);
        assert!(
            timeout_report
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("timed out")),
            "expected timeout degraded_reason: {:?}",
            timeout_report.degraded_reason
        );
    }

    #[test]
    fn shared_callee_with_higher_blast_radius_and_conflict_degree_lands_in_batch_zero_ahead_of_leaf_callers(
    ) {
        // Two leaf callers (nodes 1 and 2) both call shared callee (node 3).
        // Callee has blast_radius = 2 and conflict_degree = 2 => risk_score = 2*10 + 2*25 + 1*3 = 73.
        // Each leaf caller has blast_radius = 0 and conflict_degree = 1 => risk_score = 0*10 + 1*25 + 1*3 = 28.
        let csr = build_csr(6, &[(1, 3), (2, 3)]);
        let targets = vec![
            make_target("a_caller_1", &[1], &["src/caller_1.rs"], &[], 0),
            make_target("b_caller_2", &[2], &["src/caller_2.rs"], &[], 0),
            make_target("z_shared_callee", &[3], &["src/callee.rs"], &[], 2),
        ];

        let opts = MergeQueuePlanOptions::default();
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert!(report.verified);
        assert_eq!(report.status, "conflicts");

        let callee = report
            .targets
            .iter()
            .find(|t| t.target == "z_shared_callee")
            .unwrap();
        let caller_1 = report
            .targets
            .iter()
            .find(|t| t.target == "a_caller_1")
            .unwrap();
        let caller_2 = report
            .targets
            .iter()
            .find(|t| t.target == "b_caller_2")
            .unwrap();

        assert!(
            callee.risk_score > caller_1.risk_score && callee.risk_score > caller_2.risk_score,
            "shared callee must have strictly higher risk_score ({}) than leaf callers ({}, {})",
            callee.risk_score,
            caller_1.risk_score,
            caller_2.risk_score
        );
        assert_eq!(
            callee.batch_index, 0,
            "shared callee must land in batch 0: {:?}",
            report.compatible_batches
        );
        assert_eq!(
            caller_1.batch_index, 1,
            "caller_1 must land in batch 1: {:?}",
            report.compatible_batches
        );
        assert_eq!(
            caller_2.batch_index, 1,
            "caller_2 must land in batch 1: {:?}",
            report.compatible_batches
        );
        assert_eq!(report.recommended_order[0], "z_shared_callee");
    }

    #[test]
    fn hard_topological_order_places_low_risk_caller_after_higher_risk_callee() {
        // Node 1 (caller) calls Node 2 (callee) => a_calls_b => callee must land first.
        // Node 3 shares a conflict with Node 2 so callee also has a higher conflict_degree.
        let csr = build_csr(6, &[(1, 2)]);
        let targets = vec![
            // Caller has blast_radius = 0 (very low risk_score) and conflict_degree = 1.
            make_target("a_caller_low_risk", &[1], &["src/caller.rs"], &[], 0),
            // Callee has blast_radius = 12 (much higher risk_score) and conflict_degree = 2.
            make_target("z_callee_high_risk", &[2], &["src/callee.rs"], &[], 12),
            // Independent blocker sharing node 2's file/node so callee has conflict_degree = 2
            // and is pushed to a later batch than batch 0.
            make_target("b_indep_conflict", &[2], &["src/callee.rs"], &[], 0),
            // Completely independent target with lowest risk.
            make_target("m_indep_clean", &[4], &["src/clean.rs"], &[], 0),
        ];

        let opts = MergeQueuePlanOptions::default();
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert!(report.verified);
        assert!(
            report.conflict_matrix.iter().any(|e| {
                e.target_a == "a_caller_low_risk"
                    && e.target_b == "z_callee_high_risk"
                    && e.dependency_direction.as_deref() == Some("a_calls_b")
            }),
            "expected a_calls_b edge in conflict_matrix: {:?}",
            report.conflict_matrix
        );

        let caller_risk = report
            .targets
            .iter()
            .find(|t| t.target == "a_caller_low_risk")
            .unwrap();
        let callee_risk = report
            .targets
            .iter()
            .find(|t| t.target == "z_callee_high_risk")
            .unwrap();
        assert!(
            caller_risk.risk_score < callee_risk.risk_score,
            "test setup requires caller risk ({}) < callee risk ({})",
            caller_risk.risk_score,
            callee_risk.risk_score
        );

        let pos_callee = report
            .recommended_order
            .iter()
            .position(|t| t == "z_callee_high_risk")
            .unwrap();
        let pos_caller = report
            .recommended_order
            .iter()
            .position(|t| t == "a_caller_low_risk")
            .unwrap();
        assert!(
            pos_callee < pos_caller,
            "callee must strictly precede lower-risk caller in recommended_order: {:?}",
            report.recommended_order
        );
        assert!(
            callee_risk.batch_index < caller_risk.batch_index,
            "callee batch ({}) must strictly precede caller batch ({}): {:?}",
            callee_risk.batch_index,
            caller_risk.batch_index,
            report.compatible_batches
        );
    }

    #[test]
    fn cycles_resolve_deterministically_and_independent_targets_sort_by_risk_degree_lexical() {
        // 3-node cycle: 0 -> 1 -> 2 -> 0 (each target calls the next).
        let csr = build_csr(8, &[(0, 1), (1, 2), (2, 0)]);
        let targets = vec![
            make_target("cyc_c", &[0], &["src/c.rs"], &[], 1),
            make_target("cyc_a", &[1], &["src/a.rs"], &[], 5),
            make_target("cyc_b", &[2], &["src/b.rs"], &[], 2),
            // Independent targets with no dependency edges.
            make_target("ind_b", &[4], &["src/ib.rs"], &[], 1),
            make_target("ind_a", &[5], &["src/ia.rs"], &[], 1),
            make_target("ind_low", &[6], &["src/il.rs"], &[], 0),
        ];

        let opts = MergeQueuePlanOptions::default();
        let r1 = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);
        let r2 = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);
        assert_eq!(r1, r2, "cycle resolution must be strictly deterministic");

        // Independent targets have indegree 0 and sort by (risk_score, conflict_degree, lexical).
        assert_eq!(
            &r1.recommended_order[..3],
            &[
                "ind_low".to_string(),
                "ind_a".to_string(),
                "ind_b".to_string()
            ],
            "independent targets must sort by risk_score, conflict_degree, then lexical name: {:?}",
            r1.recommended_order
        );
        // Cycle starts at lexically smallest member `cyc_a`.
        assert_eq!(
            r1.recommended_order[3], "cyc_a",
            "cycle tie-breaker must start with lexically smallest target: {:?}",
            r1.recommended_order
        );
    }
}
