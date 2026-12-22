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
    compare_dirty_bitmaps_with_csr_and_deltas, delta_target_matches_symbol, symbol_leaf_name,
    CsrDigestLookup, RoaringBitmap, SemanticSymbolLink, SemanticSymbolRef, TargetConflictDelta,
    DEFAULT_SEMANTIC_CONFLICTS_LIMIT, MAX_SEMANTIC_CONFLICTS_LIMIT,
};
use crate::stacked::{collect_target_dirty_nodes, run_git_checked, verify_store_matches_base_sha};
use anyhow::Result;
use devmap_store::{CsrGraphReader, Store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
    /// When `true`, treat `caller_callee_1hop` links as hard batch-splitting
    /// conflicts in `conflict_matrix` and `conflict_adj`. When `false` (default),
    /// pure 1-hop links are recorded in `advisory_links` and used as soft
    /// ordering preferences in `recommended_order` without splitting batches.
    #[serde(default)]
    pub block_on_1hop: bool,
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
            block_on_1hop: false,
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
    /// True when this directed dependency edge was intentionally broken during
    /// topological ordering to resolve a strongly connected component (cycle).
    #[serde(default)]
    pub cycle_break_edge: bool,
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
    /// Soft 1-hop caller-callee ordering advisories when `block_on_1hop` is `false`.
    #[serde(default)]
    pub advisory_links: Vec<MergeQueueConflictEdge>,
    #[serde(default)]
    pub compatible_batches: Vec<CompatibleBatch>,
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
            advisory_links: Vec::new(),
            compatible_batches: Vec::new(),
        }
    }
}

/// Pre-collected target state for pure graph-based merge-queue planning.
#[derive(Debug, Clone)]
pub struct PrecollectedMergeTarget {
    pub target: String,
    pub merge_base: Option<String>,
    pub dirty: RoaringBitmap,
    pub declaration_changed: RoaringBitmap,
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
    plan_merge_queue_inner_with_git_program_and_quarantine_dir(
        engine,
        repo_root,
        targets,
        opts,
        merge_tree_git_program,
        None,
    )
}

pub(crate) fn plan_merge_queue_inner_with_git_program_and_quarantine_dir(
    engine: &StoreQueryEngine<'_>,
    repo_root: &Path,
    targets: &[String],
    opts: &MergeQueuePlanOptions,
    merge_tree_git_program: &OsStr,
    quarantine_temp_dir: Option<&Path>,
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
            declaration_changed: col.declaration_changed,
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
        let commit_target_count = resolved_commits.iter().filter(|c| c.is_some()).count();
        let commit_pairs = if commit_target_count >= 2 {
            let verified_common_base =
                verify_common_base_commits(repo_root, &resolved_commits, &base_sha, deadline);
            filter_merge_tree_candidate_pairs(
                &precollected,
                &resolved_commits,
                &base_sha,
                verified_common_base.as_ref(),
            )
        } else {
            Vec::new()
        };
        if !commit_pairs.is_empty() {
            match run_native_git_merge_tree_with_program(
                merge_tree_git_program,
                repo_root,
                &precollected,
                &commit_pairs,
                deadline,
                quarantine_temp_dir,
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

    let mut report = plan_merge_queue_from_targets(
        &precollected,
        &csr_reader,
        Some(base_sha),
        &merged_opts,
        diagnostic_note,
    );
    report.targets_requested = targets.len();
    report.truncated = report.truncated || truncated;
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
const MAX_REV_LIST_COMMITS: usize = 4_096;
const REV_LIST_STDOUT_CAP: usize = 2 * 1024 * 1024;

/// Verifies in one batched `git rev-list --parents` call which distinct commit
/// SHAs descend exclusively from `base_sha` without sharing any intermediate
/// commit with another distinct target commit.
///
/// Fails closed (`None`) on budget expiry, git failure, stdout truncation, or
/// hitting `MAX_REV_LIST_COMMITS`, causing callers to retain all pairs.
fn verify_common_base_commits(
    repo_root: &Path,
    resolved_commits: &[Option<String>],
    base_sha: &str,
    deadline: Instant,
) -> Option<HashSet<String>> {
    if !is_valid_commit_hex(base_sha) {
        return None;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }

    let mut unique_heads: Vec<&str> = Vec::new();
    let mut head_seen: HashSet<&str> = HashSet::new();
    for sha in resolved_commits.iter().flatten() {
        if sha != base_sha && is_valid_commit_hex(sha) && head_seen.insert(sha.as_str()) {
            unique_heads.push(sha.as_str());
        }
    }

    let mut verified: HashSet<String> = HashSet::new();
    verified.insert(base_sha.to_string());
    if unique_heads.is_empty() {
        return Some(verified);
    }

    let mut stdin = String::with_capacity((unique_heads.len() + 1) * 44);
    for head in &unique_heads {
        stdin.push_str(head);
        stdin.push('\n');
    }
    stdin.push('^');
    stdin.push_str(base_sha);
    stdin.push('\n');

    let max_count_arg = format!("--max-count={MAX_REV_LIST_COMMITS}");
    let mut cmd = devmap_extract::subprocess::git(
        repo_root,
        ["rev-list", "--parents", max_count_arg.as_str(), "--stdin"],
    )
    .ok()?;
    let captured = devmap_extract::subprocess::run_bounded_with_stdin(
        &mut cmd,
        stdin.as_bytes(),
        devmap_extract::subprocess::Bounds {
            deadline: remaining,
            stdout_cap: REV_LIST_STDOUT_CAP,
            stderr_cap: MERGE_TREE_STDERR_CAP,
        },
    )
    .ok()?;
    if !captured.status.success() || captured.stdout_truncated {
        return None;
    }

    let text = String::from_utf8(captured.stdout).ok()?;
    let mut parents_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(commit) = parts.next() else {
            continue;
        };
        let parents: Vec<&str> = parts.collect();
        parents_map.insert(commit, parents);
    }
    if parents_map.len() >= MAX_REV_LIST_COMMITS {
        return None;
    }

    let mut ancestors_by_head: Vec<(&str, HashSet<&str>)> = Vec::new();
    let mut commit_visit_count: HashMap<&str, usize> = HashMap::new();

    for &head in &unique_heads {
        if !parents_map.contains_key(head) {
            // Either an ancestor of `base_sha` or unreachable: cannot prove common base.
            continue;
        }
        let mut stack = vec![head];
        let mut visited: HashSet<&str> = HashSet::new();
        let mut clean = true;
        while let Some(commit) = stack.pop() {
            if !visited.insert(commit) {
                continue;
            }
            let Some(parents) = parents_map.get(commit) else {
                clean = false;
                break;
            };
            if parents.is_empty() {
                // Reached a root commit without passing through `base_sha`.
                clean = false;
                break;
            }
            for &parent in parents {
                if parent == base_sha {
                    continue;
                }
                if parents_map.contains_key(parent) {
                    stack.push(parent);
                } else {
                    // Parent lies outside `^base_sha` (rebased / different base).
                    clean = false;
                    break;
                }
            }
            if !clean {
                break;
            }
        }
        if clean {
            for &commit in &visited {
                *commit_visit_count.entry(commit).or_insert(0) += 1;
            }
            ancestors_by_head.push((head, visited));
        }
    }

    for (head, ancestors) in ancestors_by_head {
        // Every commit between `head` and `base_sha` must belong exclusively to
        // this distinct target commit; any shared commit indicates a stacked
        // relationship or shared branch history.
        if ancestors
            .iter()
            .all(|commit| commit_visit_count.get(commit).copied() == Some(1))
        {
            verified.insert(head.to_string());
        }
    }

    Some(verified)
}

/// Fail-closed path-disjoint candidate-pair pre-filter for `git merge-tree --stdin`.
///
/// Skips a commit pair `(i, j)` only when:
/// - `verified_common_base_commits` is `Some(verified)` and both targets' commits
///   are in `verified` with `merge_base == Some(base_sha)`;
/// - neither target has `truncated == true`; and
/// - neither exact `touched_files` nor file-versus-parent-directory (D/F)
///   prefixes overlap.
///
/// All other commit-resolvable pairs are retained conservatively.
fn filter_merge_tree_candidate_pairs<'a>(
    precollected: &[PrecollectedMergeTarget],
    resolved_commits: &'a [Option<String>],
    base_sha: &str,
    verified_common_base_commits: Option<&HashSet<String>>,
) -> Vec<(usize, usize, &'a str, &'a str)> {
    let all_commit_pairs = || -> Vec<(usize, usize, &'a str, &'a str)> {
        let mut pairs = Vec::new();
        for (i, commit_a) in resolved_commits.iter().enumerate() {
            let Some(sha_a) = commit_a.as_deref() else {
                continue;
            };
            for (j, commit_b) in resolved_commits.iter().enumerate().skip(i + 1) {
                let Some(sha_b) = commit_b.as_deref() else {
                    continue;
                };
                pairs.push((i, j, sha_a, sha_b));
            }
        }
        pairs
    };

    let Some(verified) = verified_common_base_commits else {
        return all_commit_pairs();
    };

    let mut unfilterable: Vec<usize> = Vec::new();
    let mut file_to_targets: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut ancestor_dir_to_targets: HashMap<&str, Vec<usize>> = HashMap::new();

    for (idx, commit_opt) in resolved_commits.iter().enumerate() {
        let Some(sha) = commit_opt.as_deref() else {
            continue;
        };
        let target = &precollected[idx];
        if target.truncated
            || target.merge_base.as_deref() != Some(base_sha)
            || !verified.contains(sha)
        {
            unfilterable.push(idx);
            continue;
        }
        for path in &target.touched_files {
            file_to_targets.entry(path.as_str()).or_default().push(idx);
            let mut prefix = path.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                let list = ancestor_dir_to_targets.entry(parent).or_default();
                if list.last().copied() != Some(idx) {
                    list.push(idx);
                }
                prefix = parent;
            }
        }
    }

    let mut retained: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut emit = |i: usize, j: usize| {
        if i == j {
            return;
        }
        let pair = if i < j { (i, j) } else { (j, i) };
        if resolved_commits[pair.0].is_some() && resolved_commits[pair.1].is_some() {
            retained.insert(pair);
        }
    };

    // Unfilterable targets conservatively pair with every other commit-resolvable target.
    for &u in &unfilterable {
        for v in 0..resolved_commits.len() {
            emit(u, v);
        }
    }

    // Exact path overlaps and file-versus-parent-directory (D/F) prefix collisions.
    for (path, file_targets) in &file_to_targets {
        for (pos, &i) in file_targets.iter().enumerate() {
            for &j in &file_targets[pos + 1..] {
                emit(i, j);
            }
        }
        if let Some(dir_targets) = ancestor_dir_to_targets.get(path) {
            for &i in file_targets {
                for &j in dir_targets {
                    emit(i, j);
                }
            }
        }
    }

    retained
        .into_iter()
        .filter_map(|(i, j)| {
            let sha_a = resolved_commits[i].as_deref()?;
            let sha_b = resolved_commits[j].as_deref()?;
            Some((i, j, sha_a, sha_b))
        })
        .collect()
}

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
    quarantine_temp_dir: Option<&Path>,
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

    // Fail closed: set up the object quarantine before spawning `git merge-tree`
    // so read-only planning never writes loose trees or blobs into `.git/objects`.
    let quarantine = match quarantine_temp_dir {
        Some(base) => devmap_extract::subprocess::ObjectQuarantine::new_in(repo_root, base),
        None => devmap_extract::subprocess::ObjectQuarantine::new(repo_root),
    }
    .map_err(|e| format!("native git merge-tree object quarantine setup failed: {e}"))?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(
            "native git merge-tree timed out: wall-clock budget exhausted before merge-tree check"
                .to_string(),
        );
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

    let mut cmd = quarantine
        .git_with_program(program, repo_root, args)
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

    // Build N-by-N conflict matrix, soft 1-hop advisories, and directed 1-hop ordering hints.
    let mut conflict_matrix: Vec<MergeQueueConflictEdge> = Vec::new();
    let mut advisory_links: Vec<MergeQueueConflictEdge> = Vec::new();
    let mut conflict_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    // Directed edges: `prereq -> dependent` (callee lands before caller).
    // `hard_topo_edges` enforces cross-batch separation for hard conflicts only;
    // `order_topo_edges` also includes soft 1-hop advisories for `recommended_order`.
    let mut hard_topo_edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut order_topo_edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut any_truncated = targets.iter().any(|t| t.truncated);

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
            // Every 1-hop caller-callee link between the pair. Without `block_on_1hop`
            // these are soft ordering advisories.
            let ungated_1hop_count = pair_report.caller_callee_linked_nodes;
            // The subset whose callee declaration drifted (signature change, missing or
            // deleted declaration). Those stay hard conflicts even without `block_on_1hop`.
            let gated_1hop = collect_declaration_gated_1hop_links(a, b, csr, cap);
            let drifted_1hop = gated_1hop.count > 0;
            let hard_1hop = drifted_1hop || (opts.block_on_1hop && ungated_1hop_count > 0);

            let ext_paths = external_by_pair.get(&(i, j));
            let has_merge_tree_conflict = ext_paths.is_some();

            let has_hard_conflict = direct_symbol_count > 0
                || path_add_add_count > 0
                || has_merge_tree_conflict
                || hard_1hop;

            if !has_hard_conflict && ungated_1hop_count == 0 {
                continue;
            }

            // A drift-gated pair reports the drifted links; otherwise report every link.
            let (caller_callee_count, caller_callee_edges, direction) = if drifted_1hop {
                (gated_1hop.count, gated_1hop.links, gated_1hop.direction)
            } else {
                (
                    ungated_1hop_count,
                    pair_report.caller_callee_links,
                    detect_1hop_direction(a, b, csr),
                )
            };
            match direction.as_deref() {
                Some("a_calls_b") => {
                    // b is callee, a is caller => prefer b before a in recommended_order.
                    order_topo_edges[j].insert(i);
                    if has_hard_conflict {
                        hard_topo_edges[j].insert(i);
                    }
                }
                Some("b_calls_a") => {
                    // a is callee, b is caller => prefer a before b in recommended_order.
                    order_topo_edges[i].insert(j);
                    if has_hard_conflict {
                        hard_topo_edges[i].insert(j);
                    }
                }
                _ => {}
            }

            let relation = if direct_symbol_count > 0 {
                "same_csr_node"
            } else if path_add_add_count > 0 {
                "path_add_add_collision"
            } else if has_merge_tree_conflict && !hard_1hop {
                "git_merge_tree"
            } else if caller_callee_count > 0 {
                "caller_callee_1hop"
            } else {
                "git_merge_tree"
            };

            let direct_symbols: Vec<SemanticSymbolRef> = pair_report
                .direct_symbols
                .into_iter()
                .filter(|s| !added_collisions.contains(&s.file_path))
                .take(cap)
                .collect();
            let merge_tree_paths: Vec<String> = ext_paths
                .map(|set| set.iter().take(cap).cloned().collect())
                .unwrap_or_default();

            let edge = MergeQueueConflictEdge {
                target_a: a.target.clone(),
                target_b: b.target.clone(),
                relation: relation.to_string(),
                direct_symbol_overlap: direct_symbol_count,
                path_add_add_collisions: path_add_add_count,
                caller_callee_links: caller_callee_count,
                git_merge_tree_conflict: has_merge_tree_conflict,
                direct_symbols,
                added_path_collisions: added_collisions.into_iter().take(cap).collect(),
                caller_callee_edges,
                merge_tree_paths,
                dependency_direction: direction,
                cycle_break_edge: false,
            };

            if has_hard_conflict {
                conflict_adj[i].insert(j);
                conflict_adj[j].insert(i);
                conflict_matrix.push(edge);
            } else {
                advisory_links.push(edge);
            }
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

    // Priority-queue Kahn's topological ordering for `recommended_order`:
    // - Both hard conflicts and soft 1-hop advisories prefer callee before caller.
    // - Independent ready targets sort by (risk_score, conflict_degree, lexical target name).
    // - Cycles resolve deterministically in lexical target order.
    let priorities: Vec<(u64, usize)> = scored
        .iter()
        .map(|s| (s.risk_score, s.conflict_degree))
        .collect();
    let (topo_order, broken_edges) =
        compute_priority_topological_order(n, &order_topo_edges, targets, &priorities);
    if !broken_edges.is_empty() {
        let target_to_idx: HashMap<&str, usize> = targets
            .iter()
            .enumerate()
            .map(|(idx, t)| (t.target.as_str(), idx))
            .collect();
        for edge in conflict_matrix.iter_mut().chain(advisory_links.iter_mut()) {
            let directed = match edge.dependency_direction.as_deref() {
                Some("a_calls_b") => target_to_idx
                    .get(edge.target_b.as_str())
                    .zip(target_to_idx.get(edge.target_a.as_str())),
                Some("b_calls_a") => target_to_idx
                    .get(edge.target_a.as_str())
                    .zip(target_to_idx.get(edge.target_b.as_str())),
                _ => None,
            };
            if let Some((&callee_idx, &caller_idx)) = directed {
                if broken_edges.contains(&(callee_idx, caller_idx)) {
                    edge.cycle_break_edge = true;
                }
            }
        }
    }
    let mut scored_by_idx: Vec<Option<ScoredTarget>> = scored.into_iter().map(Some).collect();
    let scored: Vec<ScoredTarget> = topo_order
        .into_iter()
        .filter_map(|idx| scored_by_idx[idx].take())
        .collect();

    // Build reverse prerequisite adjacency from hard conflicts only so compatible
    // batch assignment respects hard topological order without splitting batches
    // on soft 1-hop advisories.
    let mut prereqs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, outs) in hard_topo_edges.iter().enumerate() {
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

    let has_conflicts = !conflict_matrix.is_empty();

    #[cfg(feature = "parse")]
    let (status, verified, degraded_reason) = (
        if has_conflicts { "conflicts" } else { "clean" }.to_string(),
        true,
        None,
    );
    #[cfg(not(feature = "parse"))]
    let (status, verified, degraded_reason) = (
        "degraded".to_string(),
        false,
        Some(
            "devmap-query built without `parse` feature; AST extraction and declaration-change verification are unavailable"
                .to_string(),
        ),
    );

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
        has_conflicts: Some(has_conflicts),
        targets_requested: n,
        targets_analyzed: n,
        truncated: any_truncated,
        targets: target_risks,
        recommended_order,
        conflict_matrix,
        advisory_links,
        compatible_batches,
    }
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

struct DeclarationGated1Hop {
    count: usize,
    links: Vec<SemanticSymbolLink>,
    direction: Option<String>,
}

/// Collects 1-hop caller-callee links between `a` and `b` where at least one callee CSR
/// node is in `declaration_changed` (covering signature drift, missing declaration hashes,
/// deleted callees, and fail-closed fallbacks), including newly added delta call edges
/// targeting declaration-changed or deleted callees.
fn collect_declaration_gated_1hop_links(
    a: &PrecollectedMergeTarget,
    b: &PrecollectedMergeTarget,
    csr: &CsrGraphReader,
    cap: usize,
) -> DeclarationGated1Hop {
    let resolve_sym = |nid: u32,
                       primary: &HashMap<u32, SemanticSymbolRef>,
                       secondary: &HashMap<u32, SemanticSymbolRef>| {
        primary
            .get(&nid)
            .or_else(|| secondary.get(&nid))
            .cloned()
            .unwrap_or_else(|| SemanticSymbolRef {
                file_path: String::new(),
                qualified_name: format!("node#{nid}"),
            })
    };

    let mut count = 0usize;
    let mut link_set: BTreeSet<SemanticSymbolLink> = BTreeSet::new();
    let mut a_calls_b = false;
    let mut b_calls_a = false;

    if !a.dirty.is_empty() && !b.dirty.is_empty() {
        for u in a.dirty.to_vec() {
            for &target in csr.outgoing_edges(u) {
                if target != u && b.dirty.contains(target) && b.declaration_changed.contains(target)
                {
                    a_calls_b = true;
                    count += 1;
                    let caller = resolve_sym(u, &a.node_symbols, &b.node_symbols);
                    let callee = resolve_sym(target, &b.node_symbols, &a.node_symbols);
                    link_set.insert(SemanticSymbolLink {
                        caller_file: caller.file_path,
                        caller_symbol: caller.qualified_name,
                        callee_file: callee.file_path,
                        callee_symbol: callee.qualified_name,
                    });
                }
            }
        }
        for v in b.dirty.to_vec() {
            for &target in csr.outgoing_edges(v) {
                if target != v && a.dirty.contains(target) && a.declaration_changed.contains(target)
                {
                    b_calls_a = true;
                    count += 1;
                    let caller = resolve_sym(v, &b.node_symbols, &a.node_symbols);
                    let callee = resolve_sym(target, &a.node_symbols, &b.node_symbols);
                    link_set.insert(SemanticSymbolLink {
                        caller_file: caller.file_path,
                        caller_symbol: caller.qualified_name,
                        callee_file: callee.file_path,
                        callee_symbol: callee.qualified_name,
                    });
                }
            }
        }
    }

    if !a.delta.delta_call_edges.is_empty() && !b.declaration_changed.is_empty() {
        let decl_changed_syms_b: Vec<&SemanticSymbolRef> = b
            .node_symbols
            .iter()
            .filter(|(&nid, _)| b.declaration_changed.contains(nid))
            .map(|(_, sym)| sym)
            .collect();
        for edge in &a.delta.delta_call_edges {
            for callee in &decl_changed_syms_b {
                if callee.file_path == edge.caller_file
                    && symbol_leaf_name(&callee.qualified_name)
                        == symbol_leaf_name(&edge.caller_symbol)
                {
                    continue;
                }
                if delta_target_matches_symbol(&edge.callee_target, callee) {
                    a_calls_b = true;
                    if link_set.insert(SemanticSymbolLink {
                        caller_file: edge.caller_file.clone(),
                        caller_symbol: edge.caller_symbol.clone(),
                        callee_file: callee.file_path.clone(),
                        callee_symbol: callee.qualified_name.clone(),
                    }) {
                        count += 1;
                    }
                }
            }
        }
    }

    if !b.delta.delta_call_edges.is_empty() && !a.declaration_changed.is_empty() {
        let decl_changed_syms_a: Vec<&SemanticSymbolRef> = a
            .node_symbols
            .iter()
            .filter(|(&nid, _)| a.declaration_changed.contains(nid))
            .map(|(_, sym)| sym)
            .collect();
        for edge in &b.delta.delta_call_edges {
            for callee in &decl_changed_syms_a {
                if callee.file_path == edge.caller_file
                    && symbol_leaf_name(&callee.qualified_name)
                        == symbol_leaf_name(&edge.caller_symbol)
                {
                    continue;
                }
                if delta_target_matches_symbol(&edge.callee_target, callee) {
                    b_calls_a = true;
                    if link_set.insert(SemanticSymbolLink {
                        caller_file: edge.caller_file.clone(),
                        caller_symbol: edge.caller_symbol.clone(),
                        callee_file: callee.file_path.clone(),
                        callee_symbol: callee.qualified_name.clone(),
                    }) {
                        count += 1;
                    }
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

    DeclarationGated1Hop {
        count,
        links: link_set.into_iter().take(cap).collect(),
        direction,
    }
}

/// Computes strongly connected components of the induced subgraph on unplaced nodes
/// using Tarjan's algorithm and returns all nodes belonging to source SCCs (SCCs with
/// no incoming edges from any other unplaced SCC).
fn source_scc_members(n: usize, edges: &[BTreeSet<usize>], placed: &[bool]) -> Vec<usize> {
    struct TarjanState<'a> {
        edges: &'a [BTreeSet<usize>],
        placed: &'a [bool],
        index_counter: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        scc_id: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }

    impl<'a> TarjanState<'a> {
        fn strongconnect(&mut self, v: usize) {
            let v_idx = self.index_counter;
            self.indices[v] = Some(v_idx);
            self.lowlink[v] = v_idx;
            self.index_counter += 1;
            self.stack.push(v);
            self.on_stack[v] = true;

            for &w in &self.edges[v] {
                if self.placed[w] {
                    continue;
                }
                if self.indices[w].is_none() {
                    self.strongconnect(w);
                    self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                } else if self.on_stack[w] {
                    if let Some(w_idx) = self.indices[w] {
                        self.lowlink[v] = self.lowlink[v].min(w_idx);
                    }
                }
            }

            if self.lowlink[v] == v_idx {
                let cid = self.sccs.len();
                let mut component = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack[w] = false;
                    self.scc_id[w] = cid;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                self.sccs.push(component);
            }
        }
    }

    let mut state = TarjanState {
        edges,
        placed,
        index_counter: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        scc_id: vec![usize::MAX; n],
        sccs: Vec::new(),
    };

    for v in 0..n {
        if !placed[v] && state.indices[v].is_none() {
            state.strongconnect(v);
        }
    }

    let mut has_external_incoming = vec![false; state.sccs.len()];
    for u in 0..n {
        if placed[u] {
            continue;
        }
        let u_scc = state.scc_id[u];
        for &v in &edges[u] {
            if placed[v] {
                continue;
            }
            let v_scc = state.scc_id[v];
            if u_scc != v_scc {
                has_external_incoming[v_scc] = true;
            }
        }
    }

    let mut members = Vec::new();
    for (cid, comp) in state.sccs.into_iter().enumerate() {
        if !has_external_incoming[cid] {
            members.extend(comp);
        }
    }
    members
}

fn compute_priority_topological_order(
    n: usize,
    edges: &[BTreeSet<usize>],
    targets: &[PrecollectedMergeTarget],
    priorities: &[(u64, usize)],
) -> (Vec<usize>, BTreeSet<(usize, usize)>) {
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
    let mut broken_edges: BTreeSet<(usize, usize)> = BTreeSet::new();

    while order.len() < n {
        let (next, broke_cycle) = if let Some((_, _, _, u)) = ready.pop_first() {
            (u, false)
        } else {
            // Remaining unplaced nodes are in or downstream of a cycle.
            // Compute SCCs of the remaining subgraph and restrict cycle
            // tie-breaking to members of source SCCs so downstream nodes with
            // outgoing edges are never selected before their cycle prerequisites.
            let mut cycle_candidates = source_scc_members(n, edges, &placed);
            if cycle_candidates.is_empty() {
                cycle_candidates = (0..n).filter(|&i| !placed[i]).collect();
            }
            cycle_candidates.sort_by(|&a, &b| targets[a].target.cmp(&targets[b].target));
            (cycle_candidates[0], true)
        };

        if placed[next] {
            continue;
        }
        if broke_cycle {
            for (u, outs) in edges.iter().enumerate() {
                if !placed[u] && outs.contains(&next) {
                    broken_edges.insert((u, next));
                }
            }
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

    (order, broken_edges)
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
            declaration_changed: dirty.clone(),
            dirty,
            node_symbols,
            delta,
            touched_files,
            blast_radius,
            truncated: false,
        }
    }

    fn make_target_with_decl_changed(
        name: &str,
        nodes: &[u32],
        decl_changed_nodes: &[u32],
        files: &[&str],
        blast_radius: usize,
    ) -> PrecollectedMergeTarget {
        let mut t = make_target(name, nodes, files, &[], blast_radius);
        let mut dc = RoaringBitmap::new();
        for &n in decl_changed_nodes {
            dc.insert(n);
        }
        t.declaration_changed = dc;
        t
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
            block_on_1hop: true,
            external_conflicts: vec![ExternalConflictPair {
                target_a: "t_clean".to_string(),
                target_b: "t_direct_a".to_string(),
                source: "git_merge_tree".to_string(),
                paths: vec!["Cargo.lock".to_string()],
            }],
            ..Default::default()
        };

        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        #[cfg(feature = "parse")]
        {
            assert_eq!(report.status, "conflicts");
            assert!(report.verified);
            assert!(report.degraded_reason.is_none());
        }
        #[cfg(not(feature = "parse"))]
        {
            assert_eq!(report.status, "degraded");
            assert!(!report.verified);
            assert!(report
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("parse")));
        }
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
        std::fs::write(repo.join("src/shared.txt"), "a\n").unwrap();
        run_git_ok(&repo, &["add", "src/shared.txt"]);
        run_git_ok(&repo, &["commit", "-m", "a"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-b"]);
        std::fs::write(repo.join("src/shared.txt"), "b\n").unwrap();
        run_git_ok(&repo, &["add", "src/shared.txt"]);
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

        let opts = MergeQueuePlanOptions {
            block_on_1hop: true,
            ..Default::default()
        };
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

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

        let opts = MergeQueuePlanOptions {
            block_on_1hop: true,
            ..Default::default()
        };
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        #[cfg(feature = "parse")]
        assert!(report.verified);
        #[cfg(not(feature = "parse"))]
        {
            assert!(!report.verified);
            assert!(report.degraded_reason.is_some());
        }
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

    #[test]
    fn caller_callee_1hop_batches_in_parallel_when_callee_declaration_unchanged_and_splits_when_changed(
    ) {
        // Node 1 (caller) calls Node 2 (callee).
        let csr = build_csr(4, &[(1, 2)]);
        let opts = MergeQueuePlanOptions::default();

        // 1. Callee body-only edit (declaration_changed is empty on callee) -> parallel batch.
        let parallel_targets = vec![
            make_target_with_decl_changed("pr_caller", &[1], &[], &["src/caller.rs"], 1),
            make_target_with_decl_changed("pr_callee", &[2], &[], &["src/callee.rs"], 1),
        ];
        let parallel_report =
            plan_merge_queue_from_targets(&parallel_targets, &csr, None, &opts, None);
        #[cfg(feature = "parse")]
        assert_eq!(parallel_report.status, "clean");
        #[cfg(not(feature = "parse"))]
        {
            assert_eq!(parallel_report.status, "degraded");
            assert!(!parallel_report.verified);
            assert!(parallel_report.degraded_reason.is_some());
        }
        assert_eq!(parallel_report.has_conflicts, Some(false));
        assert!(parallel_report.conflict_matrix.is_empty());
        assert_eq!(
            parallel_report.compatible_batches.len(),
            1,
            "unchanged callee declaration must allow parallel batching: {:?}",
            parallel_report.compatible_batches
        );

        // 2. Callee signature change (node 2 in declaration_changed) -> blocking caller_callee_1hop,
        //    callee ordered strictly ahead of caller in separate batches.
        let drift_targets = vec![
            make_target_with_decl_changed("pr_caller", &[1], &[], &["src/caller.rs"], 0),
            make_target_with_decl_changed("pr_callee", &[2], &[2], &["src/callee.rs"], 5),
        ];
        let drift_report = plan_merge_queue_from_targets(&drift_targets, &csr, None, &opts, None);
        #[cfg(feature = "parse")]
        assert_eq!(drift_report.status, "conflicts");
        #[cfg(not(feature = "parse"))]
        {
            assert_eq!(drift_report.status, "degraded");
            assert!(!drift_report.verified);
            assert!(drift_report.degraded_reason.is_some());
        }
        assert_eq!(drift_report.has_conflicts, Some(true));
        assert_eq!(drift_report.conflict_matrix.len(), 1);
        assert_eq!(
            drift_report.conflict_matrix[0].relation,
            "caller_callee_1hop"
        );
        assert_eq!(
            drift_report.conflict_matrix[0]
                .dependency_direction
                .as_deref(),
            Some("a_calls_b")
        );
        assert_eq!(drift_report.compatible_batches.len(), 2);
        assert_eq!(
            drift_report.compatible_batches[0].targets,
            vec!["pr_callee"]
        );
        assert_eq!(
            drift_report.compatible_batches[1].targets,
            vec!["pr_caller"]
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn plan_merge_queue_gates_1hop_on_real_declaration_hash_drift() {
        let repo = scratch_path("mq-decl-hash-gating");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let callee_base = "\
pub fn compute(x: i32) -> i32 {
    let a = x + 1;
    let b = a * 2;
    if b > 10 { b - 1 } else { b + 1 }
}
";
        let caller_base = "\
use crate::callee::compute;

pub fn handle(v: i32) -> i32 {
    let res = compute(v);
    res + 10
}
";
        std::fs::write(repo.join("src/callee.rs"), callee_base).unwrap();
        std::fs::write(repo.join("src/caller.rs"), caller_base).unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) =
            index_git_tree_at_head(&repo, &["src/callee.rs", "src/caller.rs"]);

        // PR caller edits caller body.
        run_git_ok(&repo, &["checkout", "-b", "pr-caller"]);
        std::fs::write(
            repo.join("src/caller.rs"),
            caller_base.replace("res + 10", "res + 20"),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "edit caller body"]);

        // PR callee-body edits callee body only (signature intact).
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "pr-callee-body"]);
        std::fs::write(
            repo.join("src/callee.rs"),
            callee_base.replace("b - 1", "b - 2"),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "edit callee body"]);

        // PR callee-sig changes callee signature (adds parameter).
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "pr-callee-sig"]);
        std::fs::write(
            repo.join("src/callee.rs"),
            callee_base.replace(
                "pub fn compute(x: i32) -> i32",
                "pub fn compute(x: i32, scale: i32) -> i32",
            ),
        )
        .unwrap();
        run_git_ok(&repo, &["commit", "-am", "change callee signature"]);
        run_git_ok(&repo, &["checkout", "main"]);

        let store = Store::open(&db_path).expect("open store");

        // Body-only callee edit + caller edit -> clean parallel batch.
        let clean_report = plan_merge_queue(
            &repo,
            &store,
            &["pr-caller".to_string(), "pr-callee-body".to_string()],
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha.clone()),
                ..Default::default()
            },
        )
        .expect("plan clean");
        assert_eq!(
            clean_report.status, "clean",
            "clean_report={clean_report:?}"
        );
        assert_eq!(clean_report.compatible_batches.len(), 1);

        // Signature-changing callee edit + caller edit -> caller_callee_1hop conflict, callee first.
        let conflict_report = plan_merge_queue(
            &repo,
            &store,
            &["pr-caller".to_string(), "pr-callee-sig".to_string()],
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                ..Default::default()
            },
        )
        .expect("plan conflict");
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(
            conflict_report.status, "conflicts",
            "conflict_report={conflict_report:?}"
        );
        assert!(
            conflict_report
                .conflict_matrix
                .iter()
                .any(|e| e.relation == "caller_callee_1hop"),
            "expected caller_callee_1hop conflict: {:?}",
            conflict_report.conflict_matrix
        );
        assert_eq!(conflict_report.compatible_batches.len(), 2);
        assert_eq!(
            conflict_report.compatible_batches[0].targets,
            vec!["pr-callee-sig"]
        );
        assert_eq!(
            conflict_report.compatible_batches[1].targets,
            vec!["pr-caller"]
        );
    }

    #[test]
    fn soft_1hop_advisory_keeps_same_batch_clean_status_and_callee_first_order() {
        // Node 1 (caller) calls Node 2 (callee).
        // Callee has higher blast_radius so its risk_score > caller's risk_score.
        // Neither declaration drifted: a drifted callee is a hard conflict even
        // without `block_on_1hop` (see the declaration-gating tests).
        let csr = build_csr(6, &[(1, 2)]);
        let targets = vec![
            make_target_with_decl_changed("a_caller", &[1], &[], &["src/caller.rs"], 0),
            make_target_with_decl_changed("z_callee", &[2], &[], &["src/callee.rs"], 4),
        ];

        let opts = MergeQueuePlanOptions::default();
        assert!(!opts.block_on_1hop, "block_on_1hop must default to false");
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert!(report.verified);
        assert_eq!(report.status, "clean");
        assert_eq!(report.has_conflicts, Some(false));
        assert!(
            report.conflict_matrix.is_empty(),
            "soft 1-hop must not populate conflict_matrix: {:?}",
            report.conflict_matrix
        );
        assert_eq!(report.advisory_links.len(), 1);
        let adv = &report.advisory_links[0];
        assert_eq!(adv.relation, "caller_callee_1hop");
        assert!(adv.caller_callee_links > 0);
        assert_eq!(adv.dependency_direction.as_deref(), Some("a_calls_b"));

        // Both targets stay in the same compatible batch without splitting.
        assert_eq!(
            report.compatible_batches.len(),
            1,
            "soft 1-hop must not split compatible_batches: {:?}",
            report.compatible_batches
        );
        assert_eq!(
            report.compatible_batches[0].targets,
            vec!["z_callee".to_string(), "a_caller".to_string()]
        );

        // Callee still sorts ahead of caller in recommended_order.
        assert_eq!(
            report.recommended_order,
            vec!["z_callee".to_string(), "a_caller".to_string()]
        );

        // Soft advisories must not inflate conflict_degree or risk_tier.
        for t in &report.targets {
            assert_eq!(t.conflict_degree, 0);
            assert_eq!(t.batch_index, 0);
        }
        let caller = report
            .targets
            .iter()
            .find(|t| t.target == "a_caller")
            .unwrap();
        assert_eq!(caller.risk_tier, "low");
    }

    #[test]
    fn strict_block_on_1hop_restores_serial_batches_and_conflict_matrix() {
        let csr = build_csr(6, &[(1, 2)]);
        let targets = vec![
            make_target("a_caller", &[1], &["src/caller.rs"], &[], 0),
            make_target("z_callee", &[2], &["src/callee.rs"], &[], 4),
        ];

        let opts = MergeQueuePlanOptions {
            block_on_1hop: true,
            ..Default::default()
        };
        let report = plan_merge_queue_from_targets(&targets, &csr, None, &opts, None);

        assert!(report.verified);
        assert_eq!(report.status, "conflicts");
        assert_eq!(report.has_conflicts, Some(true));
        assert!(
            report.advisory_links.is_empty(),
            "strict 1-hop must promote links to conflict_matrix, not advisory_links: {:?}",
            report.advisory_links
        );
        assert_eq!(report.conflict_matrix.len(), 1);
        assert_eq!(report.conflict_matrix[0].relation, "caller_callee_1hop");
        assert_eq!(
            report.conflict_matrix[0].dependency_direction.as_deref(),
            Some("a_calls_b")
        );
        assert_eq!(
            report.compatible_batches.len(),
            2,
            "strict block_on_1hop must force serial batches: {:?}",
            report.compatible_batches
        );
        assert_eq!(
            report.compatible_batches[0].targets,
            vec!["z_callee".to_string()]
        );
        assert_eq!(
            report.compatible_batches[1].targets,
            vec!["a_caller".to_string()]
        );
        for t in &report.targets {
            assert_eq!(t.conflict_degree, 1);
        }
    }

    #[test]
    fn advisory_links_deserializes_default_when_omitted_in_legacy_json() {
        let csr = build_csr(4, &[]);
        let targets = vec![make_target("t1", &[0], &["src/a.rs"], &[], 0)];
        let report = plan_merge_queue_from_targets(
            &targets,
            &csr,
            None,
            &MergeQueuePlanOptions::default(),
            None,
        );
        let mut value = serde_json::to_value(&report).expect("serialize report");
        value
            .as_object_mut()
            .expect("json object")
            .remove("advisory_links");
        let decoded: MergeQueuePlanReport =
            serde_json::from_value(value).expect("deserialize legacy json without advisory_links");
        assert!(decoded.advisory_links.is_empty());
        assert_eq!(decoded, report);
    }

    #[test]
    fn cycle_break_edge_marks_only_broken_back_edge_in_3_node_cycle() {
        // 3-node cycle: 0 (cyc_c) calls 1 (cyc_a), 1 calls 2 (cyc_b), 2 calls 0.
        // Callee-before-caller edges: cyc_a -> cyc_c -> cyc_b -> cyc_a.
        // Breaking at lexically smallest `cyc_a` breaks only `cyc_b -> cyc_a` (cyc_a calls cyc_b).
        let csr = build_csr(6, &[(0, 1), (1, 2), (2, 0)]);
        let targets = vec![
            make_target("cyc_c", &[0], &["src/c.rs"], &[], 1),
            make_target("cyc_a", &[1], &["src/a.rs"], &[], 5),
            make_target("cyc_b", &[2], &["src/b.rs"], &[], 2),
        ];

        let report = plan_merge_queue_from_targets(
            &targets,
            &csr,
            None,
            &MergeQueuePlanOptions::default(),
            None,
        );
        assert!(report.verified);
        assert_eq!(report.recommended_order, vec!["cyc_a", "cyc_c", "cyc_b"]);
        assert_eq!(report.conflict_matrix.len(), 3);

        let broken: Vec<&MergeQueueConflictEdge> = report
            .conflict_matrix
            .iter()
            .filter(|e| e.cycle_break_edge)
            .collect();
        assert_eq!(
            broken.len(),
            1,
            "expected exactly one cycle_break_edge in 3-node cycle: {:?}",
            report.conflict_matrix
        );
        assert_eq!(broken[0].target_a, "cyc_a");
        assert_eq!(broken[0].target_b, "cyc_b");
        assert_eq!(broken[0].dependency_direction.as_deref(), Some("a_calls_b"));

        // Verify batch invariant: unmarked edges satisfy callee_batch < caller_batch,
        // marked cycle-break edges satisfy callee_batch != caller_batch.
        let batch_of: HashMap<&str, usize> = report
            .targets
            .iter()
            .map(|t| (t.target.as_str(), t.batch_index))
            .collect();
        for edge in &report.conflict_matrix {
            let (callee, caller) = match edge.dependency_direction.as_deref() {
                Some("a_calls_b") => (edge.target_b.as_str(), edge.target_a.as_str()),
                Some("b_calls_a") => (edge.target_a.as_str(), edge.target_b.as_str()),
                _ => continue,
            };
            let callee_batch = batch_of[callee];
            let caller_batch = batch_of[caller];
            if edge.cycle_break_edge {
                assert_ne!(callee_batch, caller_batch);
            } else {
                assert!(
                    callee_batch < caller_batch,
                    "unmarked edge {callee} -> {caller} must satisfy callee_batch ({callee_batch}) < caller_batch ({caller_batch})"
                );
            }
        }
    }

    #[test]
    fn cycle_tie_breaking_uses_source_scc_not_lexically_smaller_downstream_chain() {
        // 3-node cycle among cyc_b(0), cyc_c(1), cyc_d(2):
        //   0 calls 1, 1 calls 2, 2 calls 0 => topo cycle: 1 -> 0 -> 2 -> 1.
        // Downstream chain with lexically smaller names:
        //   a_mid(3) calls cyc_b(0) => topo edge 0 -> 3
        //   a_leaf(4) calls a_mid(3) => topo edge 3 -> 4
        // `a_mid` has an outgoing topo edge (3 -> 4) AND is lexically smaller than `cyc_b`,
        // but it is NOT in the source SCC, so cycle breaking must pick `cyc_b` first.
        let csr = build_csr(6, &[(0, 1), (1, 2), (2, 0), (3, 0), (4, 3)]);
        let targets = vec![
            make_target("cyc_b", &[0], &["src/b.rs"], &[], 1),
            make_target("cyc_c", &[1], &["src/c.rs"], &[], 1),
            make_target("cyc_d", &[2], &["src/d.rs"], &[], 1),
            make_target("a_mid", &[3], &["src/mid.rs"], &[], 1),
            make_target("a_leaf", &[4], &["src/leaf.rs"], &[], 1),
        ];

        let report = plan_merge_queue_from_targets(
            &targets,
            &csr,
            None,
            &MergeQueuePlanOptions::default(),
            None,
        );
        assert!(report.verified);

        let pos = |name: &str| {
            report
                .recommended_order
                .iter()
                .position(|t| t == name)
                .unwrap()
        };
        assert_eq!(
            report.recommended_order[0], "cyc_b",
            "source SCC member cyc_b must be broken before lexically smaller downstream a_mid: {:?}",
            report.recommended_order
        );
        assert!(
            pos("cyc_b") < pos("a_mid") && pos("a_mid") < pos("a_leaf"),
            "downstream chain must follow cycle prerequisites: {:?}",
            report.recommended_order
        );

        let batch_of: HashMap<&str, usize> = report
            .targets
            .iter()
            .map(|t| (t.target.as_str(), t.batch_index))
            .collect();
        assert!(batch_of["cyc_b"] < batch_of["a_mid"]);
        assert!(batch_of["a_mid"] < batch_of["a_leaf"]);

        // Only the intra-SCC back-edge should be marked cycle_break_edge; downstream edges must remain unmarked.
        let broken: Vec<(&str, &str)> = report
            .conflict_matrix
            .iter()
            .filter(|e| e.cycle_break_edge)
            .map(|e| (e.target_a.as_str(), e.target_b.as_str()))
            .collect();
        assert_eq!(broken.len(), 1, "expected 1 broken edge: {:?}", broken);
        for edge in &report.conflict_matrix {
            if edge.target_a == "a_mid"
                || edge.target_b == "a_mid"
                || edge.target_a == "a_leaf"
                || edge.target_b == "a_leaf"
            {
                assert!(
                    !edge.cycle_break_edge,
                    "downstream acyclic edge must not be marked cycle_break_edge: {:?}",
                    edge
                );
            }
        }
    }

    #[test]
    fn cycle_tie_breaking_breaks_upstream_scc_before_lexically_smaller_downstream_scc() {
        // Upstream SCC: z1(0), z2(1), z3(2) with calls 0->1->2->0 (topo 1->0->2->1).
        // Downstream SCC: a1(3), a2(4), a3(5) with calls 3->4->5->3 (topo 4->3->5->4).
        // Cross-SCC dependency: a1(3) calls z1(0) => topo edge 0 -> 3 (z1 before a1).
        let csr = build_csr(6, &[(0, 1), (1, 2), (2, 0), (3, 4), (4, 5), (5, 3), (3, 0)]);
        let targets = vec![
            make_target("z1", &[0], &["src/z1.rs"], &[], 1),
            make_target("z2", &[1], &["src/z2.rs"], &[], 1),
            make_target("z3", &[2], &["src/z3.rs"], &[], 1),
            make_target("a1", &[3], &["src/a1.rs"], &[], 1),
            make_target("a2", &[4], &["src/a2.rs"], &[], 1),
            make_target("a3", &[5], &["src/a3.rs"], &[], 1),
        ];

        let report = plan_merge_queue_from_targets(
            &targets,
            &csr,
            None,
            &MergeQueuePlanOptions::default(),
            None,
        );
        assert!(report.verified);
        assert_eq!(
            report.recommended_order[0], "z1",
            "upstream source SCC must be broken before lexically smaller downstream SCC: {:?}",
            report.recommended_order
        );

        let batch_of: HashMap<&str, usize> = report
            .targets
            .iter()
            .map(|t| (t.target.as_str(), t.batch_index))
            .collect();
        assert!(
            batch_of["z1"] < batch_of["a1"],
            "cross-SCC edge z1 -> a1 must be strictly satisfied: {:?}",
            batch_of
        );

        // Exactly two intra-SCC back-edges should be marked; cross-SCC edge z1 -> a1 must remain unmarked.
        let broken_count = report
            .conflict_matrix
            .iter()
            .filter(|e| e.cycle_break_edge)
            .count();
        assert_eq!(broken_count, 2);
        let cross_edge = report
            .conflict_matrix
            .iter()
            .find(|e| {
                (e.target_a == "z1" && e.target_b == "a1")
                    || (e.target_a == "a1" && e.target_b == "z1")
            })
            .expect("cross-SCC edge z1/a1");
        assert!(!cross_edge.cycle_break_edge);
    }

    #[test]
    fn cycle_break_edge_deserializes_false_when_omitted_in_legacy_json() {
        let csr = build_csr(4, &[(1, 2)]);
        let targets = vec![
            make_target("caller", &[1], &["src/caller.rs"], &[], 1),
            make_target("callee", &[2], &["src/callee.rs"], &[], 1),
        ];
        let report = plan_merge_queue_from_targets(
            &targets,
            &csr,
            None,
            &MergeQueuePlanOptions::default(),
            None,
        );
        assert_eq!(report.conflict_matrix.len(), 1);
        let mut value = serde_json::to_value(&report).expect("serialize report");
        value["conflict_matrix"][0]
            .as_object_mut()
            .expect("edge object")
            .remove("cycle_break_edge");
        let decoded: MergeQueuePlanReport = serde_json::from_value(value)
            .expect("deserialize legacy json without cycle_break_edge");
        assert!(!decoded.conflict_matrix[0].cycle_break_edge);
        assert_eq!(decoded, report);
    }

    #[cfg(feature = "parse")]
    fn count_loose_objects(objects_dir: &Path) -> usize {
        let mut count = 0usize;
        let Ok(entries) = std::fs::read_dir(objects_dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            if let Ok(sub) = std::fs::read_dir(entry.path()) {
                count += sub.flatten().count();
            }
        }
        count
    }

    #[cfg(feature = "parse")]
    #[test]
    fn native_git_merge_tree_quarantine_leaves_git_objects_and_fsck_unchanged() {
        let repo = scratch_path("quarantine-zero-odb-mutation");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn base() -> i32 { 0 }\n").unwrap();
        std::fs::write(repo.join("README.md"), "line 1\nline 2\n").unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        // Two branches conflicting on README.md (forces merge-tree to write
        // merged trees and conflict blobs) plus a third disjoint branch.
        run_git_ok(&repo, &["checkout", "-b", "br-conflict-a"]);
        std::fs::write(repo.join("README.md"), "conflict a\nline 2\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "conflict-a"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-conflict-b"]);
        std::fs::write(repo.join("README.md"), "conflict b\nline 2\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "conflict-b"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-disjoint"]);
        std::fs::write(repo.join("NOTES.md"), "independent\n").unwrap();
        run_git_ok(&repo, &["add", "NOTES.md"]);
        run_git_ok(&repo, &["commit", "-m", "disjoint"]);
        run_git_ok(&repo, &["checkout", "main"]);

        let objects_dir = repo.join(".git").join("objects");
        let before_loose = count_loose_objects(&objects_dir);
        let before_fsck = run_git_ok(&repo, &["fsck", "--dangling", "--no-progress"]);

        let store = Store::open(&db_path).expect("open store");
        let targets = vec![
            "br-conflict-a".to_string(),
            "br-conflict-b".to_string(),
            "br-disjoint".to_string(),
        ];
        let report = plan_merge_queue(
            &repo,
            &store,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                include_merge_tree: true,
                ..Default::default()
            },
        )
        .expect("plan_merge_queue");

        let after_loose = count_loose_objects(&objects_dir);
        let after_fsck = run_git_ok(&repo, &["fsck", "--dangling", "--no-progress"]);
        let _ = std::fs::remove_dir_all(&repo);

        assert!(report.verified, "report={report:?}");
        assert_eq!(report.status, "conflicts");
        assert!(
            report
                .conflict_matrix
                .iter()
                .any(|e| e.git_merge_tree_conflict
                    && e.merge_tree_paths.contains(&"README.md".to_string())),
            "expected README.md merge-tree conflict: {:?}",
            report.conflict_matrix
        );
        assert_eq!(
            after_loose, before_loose,
            "plan_merge_queue must add zero loose objects to .git/objects"
        );
        assert_eq!(
            after_fsck, before_fsck,
            "plan_merge_queue must add zero dangling objects to git fsck --dangling"
        );
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn native_git_merge_tree_quarantine_setup_failure_degrades_without_spawning_merge_tree() {
        use std::os::unix::fs::PermissionsExt;

        let repo = scratch_path("quarantine-setup-fail");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        run_git_ok(&repo, &["checkout", "-b", "br-a"]);
        std::fs::write(repo.join("src/shared.txt"), "a\n").unwrap();
        run_git_ok(&repo, &["add", "src/shared.txt"]);
        run_git_ok(&repo, &["commit", "-m", "a"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-b"]);
        std::fs::write(repo.join("src/shared.txt"), "b\n").unwrap();
        run_git_ok(&repo, &["add", "src/shared.txt"]);
        run_git_ok(&repo, &["commit", "-m", "b"]);
        run_git_ok(&repo, &["checkout", "main"]);

        let scratch = scratch_path("quarantine-fail-hook");
        std::fs::create_dir_all(&scratch).unwrap();
        let file_as_temp_dir = scratch.join("not-a-directory");
        std::fs::write(&file_as_temp_dir, b"blocker").unwrap();
        let spawn_marker = scratch.join("merge-tree-was-spawned");
        let fake_git = scratch.join("git-marker");
        std::fs::write(
            &fake_git,
            format!(
                "#!/bin/sh\necho spawned > \"{}\"\nexit 0\n",
                spawn_marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = Store::open(&db_path).expect("open store");
        let engine = StoreQueryEngine::new(&store);
        let targets = vec!["br-a".to_string(), "br-b".to_string()];

        let report = plan_merge_queue_inner_with_git_program_and_quarantine_dir(
            &engine,
            &repo,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                include_merge_tree: true,
                ..Default::default()
            },
            fake_git.as_os_str(),
            Some(&file_as_temp_dir),
        )
        .expect("plan_merge_queue");

        let spawned = spawn_marker.exists();
        let _ = std::fs::remove_dir_all(&scratch);
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(report.status, "degraded");
        assert!(!report.verified);
        assert_eq!(report.has_conflicts, None);
        assert!(
            report
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("quarantine")),
            "expected quarantine setup failure in degraded_reason: {:?}",
            report.degraded_reason
        );
        assert!(
            !spawned,
            "git merge-tree must never be spawned when quarantine setup fails"
        );
    }

    #[test]
    fn filter_merge_tree_candidate_pairs_excludes_disjoint_and_retains_overlaps_df_stacked_and_truncated(
    ) {
        let base_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha_disj_a = "1111111111111111111111111111111111111111";
        let sha_disj_b = "2222222222222222222222222222222222222222";
        let sha_overlap = "3333333333333333333333333333333333333333";
        let sha_df_file = "4444444444444444444444444444444444444444";
        let sha_df_dir = "5555555555555555555555555555555555555555";
        let sha_stacked = "6666666666666666666666666666666666666666";
        let sha_trunc = "7777777777777777777777777777777777777777";

        let mut t_trunc = make_target("trunc", &[], &["src/trunc.rs"], &[], 0);
        t_trunc.truncated = true;

        let precollected = vec![
            make_target("disj_a", &[], &["src/a.rs"], &[], 0), // 0
            make_target("disj_b", &[], &["src/b.rs"], &[], 0), // 1
            make_target("overlap", &[], &["src/a.rs"], &[], 0), // 2 (exact overlap with 0)
            make_target("df_file", &[], &["pkg/node"], &[], 0), // 3 (D/F with 4)
            make_target("df_dir", &[], &["pkg/node/sub/x.rs"], &[], 0), // 4 (D/F with 3)
            make_target("stacked", &[], &["src/stack.rs"], &[], 0), // 5 (unverified commit)
            t_trunc,                                           // 6 (truncated)
        ];
        let resolved: Vec<Option<String>> = vec![
            Some(sha_disj_a.to_string()),
            Some(sha_disj_b.to_string()),
            Some(sha_overlap.to_string()),
            Some(sha_df_file.to_string()),
            Some(sha_df_dir.to_string()),
            Some(sha_stacked.to_string()),
            Some(sha_trunc.to_string()),
        ];

        // Verified set omits `sha_stacked` (representing a stacked/unverified branch).
        let verified: HashSet<String> = [
            base_sha,
            sha_disj_a,
            sha_disj_b,
            sha_overlap,
            sha_df_file,
            sha_df_dir,
            sha_trunc,
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let pairs: BTreeSet<(usize, usize)> =
            filter_merge_tree_candidate_pairs(&precollected, &resolved, base_sha, Some(&verified))
                .into_iter()
                .map(|(i, j, _, _)| (i, j))
                .collect();

        // Provably disjoint pairs sharing the verified common base are excluded.
        assert!(!pairs.contains(&(0, 1)), "disj_a vs disj_b must be skipped");
        assert!(
            !pairs.contains(&(1, 2)),
            "disj_b vs overlap must be skipped"
        );
        assert!(
            !pairs.contains(&(0, 3)),
            "disj_a vs df_file must be skipped"
        );
        assert!(!pairs.contains(&(0, 4)), "disj_a vs df_dir must be skipped");
        assert!(
            !pairs.contains(&(1, 3)),
            "disj_b vs df_file must be skipped"
        );
        assert!(!pairs.contains(&(1, 4)), "disj_b vs df_dir must be skipped");

        // Exact path overlap and D/F prefix collision are retained.
        assert!(
            pairs.contains(&(0, 2)),
            "exact path overlap (0, 2) must be retained"
        );
        assert!(
            pairs.contains(&(3, 4)),
            "D/F prefix collision (3, 4) must be retained"
        );

        // Stacked (unverified) target 5 and truncated target 6 pair conservatively with everyone.
        for other in 0..7 {
            if other != 5 {
                let p = (other.min(5), other.max(5));
                assert!(
                    pairs.contains(&p),
                    "stacked target pair {p:?} must be retained"
                );
            }
            if other != 6 {
                let p = (other.min(6), other.max(6));
                assert!(
                    pairs.contains(&p),
                    "truncated target pair {p:?} must be retained"
                );
            }
        }

        // When verification fails (None), all N*(N-1)/2 pairs are retained fail-closed.
        let all_pairs = filter_merge_tree_candidate_pairs(&precollected, &resolved, base_sha, None);
        assert_eq!(all_pairs.len(), 7 * 6 / 2);
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn plan_merge_queue_prefilter_excludes_disjoint_pairs_and_retains_overlap_df_and_stacked_in_stdin(
    ) {
        use std::os::unix::fs::PermissionsExt;

        let repo = scratch_path("prefilter-stdin-integration");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn base() -> i32 { 0 }\n").unwrap();
        std::fs::write(repo.join("src/shared.txt"), "base\n").unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "base"]);
        let (db_path, base_sha) = index_git_tree_at_head(&repo, &["src/lib.rs"]);

        // Two disjoint branches on common base.
        run_git_ok(&repo, &["checkout", "-b", "br-disj-1"]);
        std::fs::write(repo.join("src/disj_1.txt"), "one\n").unwrap();
        run_git_ok(&repo, &["add", "src/disj_1.txt"]);
        run_git_ok(&repo, &["commit", "-m", "disj-1"]);
        let sha_disj_1 = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-disj-2"]);
        std::fs::write(repo.join("src/disj_2.txt"), "two\n").unwrap();
        run_git_ok(&repo, &["add", "src/disj_2.txt"]);
        run_git_ok(&repo, &["commit", "-m", "disj-2"]);
        let sha_disj_2 = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Two branches with exact path overlap.
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-ov-1"]);
        std::fs::write(repo.join("src/shared.txt"), "ov-1\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "ov-1"]);
        let sha_ov_1 = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-ov-2"]);
        std::fs::write(repo.join("src/shared.txt"), "ov-2\n").unwrap();
        run_git_ok(&repo, &["commit", "-am", "ov-2"]);
        let sha_ov_2 = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Two branches with a directory-versus-file (D/F) prefix collision.
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-df-file"]);
        std::fs::create_dir_all(repo.join("pkg")).unwrap();
        std::fs::write(repo.join("pkg/item"), "file\n").unwrap();
        run_git_ok(&repo, &["add", "pkg/item"]);
        run_git_ok(&repo, &["commit", "-m", "df-file"]);
        let sha_df_file = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-df-dir"]);
        std::fs::create_dir_all(repo.join("pkg/item")).unwrap();
        std::fs::write(repo.join("pkg/item/child.txt"), "dir-child\n").unwrap();
        run_git_ok(&repo, &["add", "pkg/item/child.txt"]);
        run_git_ok(&repo, &["commit", "-m", "df-dir"]);
        let sha_df_dir = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        // Stacked parent + child branches (disjoint files from each other, but share parent commit).
        run_git_ok(&repo, &["checkout", &base_sha]);
        run_git_ok(&repo, &["checkout", "-b", "br-stack-p"]);
        std::fs::write(repo.join("src/stack_p.txt"), "parent\n").unwrap();
        run_git_ok(&repo, &["add", "src/stack_p.txt"]);
        run_git_ok(&repo, &["commit", "-m", "stack-p"]);
        let sha_stack_p = run_git_ok(&repo, &["rev-parse", "HEAD"]);

        run_git_ok(&repo, &["checkout", "-b", "br-stack-c"]);
        std::fs::write(repo.join("src/stack_c.txt"), "child\n").unwrap();
        run_git_ok(&repo, &["add", "src/stack_c.txt"]);
        run_git_ok(&repo, &["commit", "-m", "stack-c"]);
        let sha_stack_c = run_git_ok(&repo, &["rev-parse", "HEAD"]);
        run_git_ok(&repo, &["checkout", "main"]);

        // Wrapper around real git that records stdin passed to `merge-tree --stdin`.
        let hook_dir = scratch_path("prefilter-git-recorder");
        std::fs::create_dir_all(&hook_dir).unwrap();
        let recorded_stdin = hook_dir.join("merge_tree_stdin.txt");
        let wrapper = hook_dir.join("git-record");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nis_mt=0\nfor a in \"$@\"; do\n  if [ \"$a\" = \"merge-tree\" ]; then is_mt=1; fi\ndone\nif [ \"$is_mt\" -eq 1 ]; then\n  cat > \"{rec}\"\n  exec git \"$@\" < \"{rec}\"\nelse\n  exec git \"$@\"\nfi\n",
                rec = recorded_stdin.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = Store::open(&db_path).expect("open store");
        let engine = StoreQueryEngine::new(&store);
        let targets = vec![
            "br-disj-1".to_string(),
            "br-disj-2".to_string(),
            "br-ov-1".to_string(),
            "br-ov-2".to_string(),
            "br-df-file".to_string(),
            "br-df-dir".to_string(),
            "br-stack-p".to_string(),
            "br-stack-c".to_string(),
        ];
        let report = plan_merge_queue_inner_with_git_program(
            &engine,
            &repo,
            &targets,
            &MergeQueuePlanOptions {
                base_ref: Some(base_sha),
                include_merge_tree: true,
                ..Default::default()
            },
            wrapper.as_os_str(),
        )
        .expect("plan_merge_queue");

        let stdin_log = std::fs::read_to_string(&recorded_stdin).expect("read recorded stdin");
        let _ = std::fs::remove_dir_all(&hook_dir);
        let _ = std::fs::remove_dir_all(&repo);

        assert!(report.verified, "report={report:?}");
        let sent_pairs: BTreeSet<(String, String)> = stdin_log
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let a = parts.next()?.to_string();
                let b = parts.next()?.to_string();
                Some(if a <= b { (a, b) } else { (b, a) })
            })
            .collect();
        let has_pair = |a: &str, b: &str| {
            let key = if a <= b {
                (a.to_string(), b.to_string())
            } else {
                (b.to_string(), a.to_string())
            };
            sent_pairs.contains(&key)
        };

        // Provably path-disjoint pairs on the verified common base are excluded from stdin.
        assert!(
            !has_pair(&sha_disj_1, &sha_disj_2),
            "disjoint pair (br-disj-1, br-disj-2) must be excluded from merge-tree --stdin: {sent_pairs:?}"
        );
        assert!(
            !has_pair(&sha_disj_1, &sha_ov_1),
            "disjoint pair (br-disj-1, br-ov-1) must be excluded from merge-tree --stdin: {sent_pairs:?}"
        );
        assert!(
            !has_pair(&sha_disj_1, &sha_df_file),
            "disjoint pair (br-disj-1, br-df-file) must be excluded from merge-tree --stdin: {sent_pairs:?}"
        );

        // Exact overlap, D/F collision, and stacked branches are retained.
        assert!(
            has_pair(&sha_ov_1, &sha_ov_2),
            "exact overlap pair (br-ov-1, br-ov-2) must be sent to merge-tree --stdin"
        );
        assert!(
            has_pair(&sha_df_file, &sha_df_dir),
            "D/F collision pair (br-df-file, br-df-dir) must be sent to merge-tree --stdin"
        );
        assert!(
            has_pair(&sha_stack_p, &sha_stack_c),
            "stacked pair (br-stack-p, br-stack-c) must be sent to merge-tree --stdin"
        );
    }
}
