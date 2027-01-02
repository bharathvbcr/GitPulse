// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic local-first PR triage aggregator and optional Lappi advisor.
//!
//! Combines three local signals with zero network calls:
//! 1. Local Git diff scope (branch diff, already-loaded PR paths, or working tree).
//! 2. Cross-worktree collision risk ([`crate::insights::collision_risk`]).
//! 3. DevMap blast-radius impact ([`crate::codeintel::impact`]).
//!
//! When the user explicitly opts in via `LappiSettings::ask_on_pr_triage`,
//! sends a bounded, redacted local triage summary to the local `qd` Unix socket
//! (`gitpulse.pr_triage`, schema version 1) within [`super::ASK_DEADLINE`].
//! `Outcome::Unavailable` (`socket_not_found`, etc.) and
//! `Outcome::RequestRefused` (`task_not_trained`) always degrade cleanly so the
//! deterministic local triage facts render without errors or blocking retries.
//!
//! Advisory and admission-only: never auto-merges, auto-approves, or blocks Git
//! commands.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::diff_dedup::{
    cluster_diff_candidates, DedupCluster, DedupMatchKind, DiffCandidate, DEFAULT_TYPE3_THRESHOLD,
};
use crate::engine::git_cli::{git_text, validate_repo_git_safe};
use crate::engine::git_reader::GitReader;
use crate::github::orchestrate::{LEGACY_PR_REF_PREFIX, PR_REF_PREFIX};
use crate::github::PrAction;
use crate::ipc_error::CommandError;

use super::client::{self, NotAskedReason, Outcome, UnavailableReason};
use super::record::{Appended, PendingIndex, PrTriageDecisionInput, PrTriageObservedAction, Store};
use super::{now_rfc3339, record, request, ASK_DEADLINE};

/// Maximum changed files included in the triage report and advisor context.
pub const MAX_REPORT_FILES: usize = 64;
/// Maximum changed files queried against DevMap impact to bound local latency.
pub const MAX_IMPACT_FILES: usize = 16;
/// Maximum locally discovered peer PR refs scanned for cross-PR file overlap.
pub const MAX_STACK_SCAN_PRS: usize = 32;
/// Maximum open pull requests triaged in a single batch call.
pub const MAX_BATCH_PRS: usize = 32;
/// Default wall-clock budget for budgeted batch PR list triage.
pub const BATCH_WALL_BUDGET: Duration = Duration::from_millis(1_500);
/// Default cap on total DevMap impact queries across an entire batch call.
pub const MAX_BATCH_IMPACT_QUERIES: usize = 24;
/// Token budget per DevMap impact query.
const IMPACT_TOKEN_BUDGET: u32 = 2_000;
/// Maximum serialized JSON bytes for the redacted advisor context payload.
pub const MAX_TRIAGE_CONTEXT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageDiffFile {
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageDiffScope {
    /// `"branch_diff"` | `"pr_paths"` | `"working_tree"` | `"empty"`.
    pub source: String,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub file_count: u32,
    pub additions: u32,
    pub deletions: u32,
    pub truncated: bool,
    pub files: Vec<PrTriageDiffFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageCollisionItem {
    pub path: String,
    pub worktree_count: u32,
    pub branches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageCollisionSummary {
    pub scan_ok: bool,
    pub scan_error: Option<String>,
    pub overlapping_pr_files: u32,
    pub repo_overlapping_files: u32,
    pub worktrees_involved: u32,
    pub scanned_worktrees: u32,
    pub truncated: bool,
    pub items: Vec<PrTriageCollisionItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageStackConflictItem {
    pub pr_number: u64,
    pub ref_name: String,
    pub overlapping_files: u32,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageStackConflictSummary {
    pub scanned_prs: u32,
    pub conflicting_prs: u32,
    pub overlapping_files: u32,
    pub truncated: bool,
    pub items: Vec<PrTriageStackConflictItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageImpactItem {
    pub path: String,
    pub impacted_edges: u32,
    pub impacted_files: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageImpactSummary {
    pub available: bool,
    pub reason: Option<String>,
    pub checked_files: u32,
    pub skipped_files: u32,
    pub total_impacted_edges: u32,
    pub total_impacted_files: u32,
    pub items: Vec<PrTriageImpactItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageAdvisor {
    pub enabled: bool,
    /// `"disabled"` | `"answered"` | `"abstained"` | `"refused"` | `"unavailable"` | `"backend_failed"` | `"not_asked"`.
    pub status: String,
    pub reason: Option<String>,
    /// Populated only when the local model answered with a known priority from
    /// [`request::PR_TRIAGE_PRIORITIES`].
    pub advisory_label: Option<String>,
    /// Optional stack-conflict classification from [`request::PR_TRIAGE_STACK_CONFLICTS`].
    #[serde(default)]
    pub stack_conflict_label: Option<String>,
    /// Optional reviewer-routing classification from [`request::PR_TRIAGE_REVIEWER_ROUTES`].
    #[serde(default)]
    pub reviewer_route_label: Option<String>,
    pub backend: Option<String>,
    pub latency_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageReport {
    /// Deterministic local risk level: `"low"` | `"medium"` | `"high"` | `"unknown"`.
    pub deterministic_risk: String,
    pub reasons: Vec<String>,
    pub diff: PrTriageDiffScope,
    pub collisions: PrTriageCollisionSummary,
    #[serde(default)]
    pub stack_conflicts: PrTriageStackConflictSummary,
    pub impact: PrTriageImpactSummary,
    pub advisor: PrTriageAdvisor,
    pub generated_at: String,
}

/// Inputs for local-first PR or branch triage.
#[derive(Debug, Clone, Default)]
pub struct PrTriageRequest<'a> {
    pub pr_number: Option<u64>,
    pub base_ref: Option<&'a str>,
    pub head_ref: Option<&'a str>,
    pub head_oid: Option<&'a str>,
    pub paths: Option<&'a [String]>,
}

/// One pull request descriptor passed to [`triage_pr_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageBatchItemInput {
    pub number: u64,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub head_ref: Option<String>,
    #[serde(default)]
    pub head_oid: Option<String>,
}

/// Compact local triage summary for one pull request in a batch list scan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageBatchEntry {
    pub number: u64,
    pub head_oid: Option<String>,
    /// `"high"` | `"medium"` | `"low"` | `"unknown"`.
    pub deterministic_risk: String,
    pub reasons: Vec<String>,
    pub diff_source: String,
    pub file_count: u32,
    pub additions: u32,
    pub deletions: u32,
    pub overlapping_pr_files: u32,
    pub stack_conflict_prs: u32,
    pub stack_conflict_files: u32,
    pub impact_available: bool,
    pub total_impacted_files: u32,
    pub total_impacted_edges: u32,
    pub budget_exhausted: bool,
    pub advisor_status: String,
    pub advisory_label: Option<String>,
    /// Canonical PR number when this PR matches another PR in the batch via
    /// Stage-1 `patch_id` or Stage-2 AST deduplication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<u64>,
    /// Match kind classifying the relationship to `duplicate_of`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_match_kind: Option<DedupMatchKind>,
}

/// Result of a budgeted local batch PR triage pass (zero network calls).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PrTriageBatchReport {
    pub items: Vec<PrTriageBatchEntry>,
    pub triaged_count: u32,
    pub budget_exhausted: bool,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub generated_at: String,
    /// Local deterministic (`PatchId`, `Type1Exact`) and advisory
    /// (`Type2Structural`, `Type3NearClone`) duplicate clusters across triaged PRs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_clusters: Vec<DedupCluster>,
}

/// Runs deterministic local PR triage and, if `ask_on_pr_triage` is enabled in
/// `tool_config`, consults the local Lappi Unix socket within [`ASK_DEADLINE`].
///
/// When `record_caller_data` is enabled and `LAPPI_COLLECT` is not `"0"`,
/// appends a redacted `gitpulse.pr_triage` decision line to the local
/// held-out caller-record store and remembers the record id for pairing with
/// a subsequent review or merge action. Recording failures never fail triage.
pub fn triage_pr(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
) -> Result<PrTriageReport, CommandError> {
    let settings = crate::tool_config::lappi_settings();
    let forced_off = record::collect_forced_off();
    triage_pr_gated(
        repo_path,
        req,
        &settings,
        forced_off,
        |ask, recording| {
            (
                ask.then(client::socket_path).flatten(),
                recording.then(super::default_store).flatten(),
            )
        },
        ASK_DEADLINE,
    )
}

/// [`triage_pr`] with settings, `LAPPI_COLLECT=0` override, and transport
/// resolver passed in so tests can verify that disabled recording never opens
/// or looks up the caller-record store.
pub(super) fn triage_pr_gated<'a>(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
    settings: &crate::tool_config::LappiSettings,
    collect_forced_off: bool,
    resolve: impl FnOnce(bool, bool) -> (Option<std::path::PathBuf>, Option<&'a Store>),
    deadline: Duration,
) -> Result<PrTriageReport, CommandError> {
    let ask = settings.ask_on_pr_triage;
    let recording = settings.record_caller_data && !collect_forced_off;
    let (socket, store) = if ask || recording {
        resolve(ask, recording)
    } else {
        (None, None)
    };
    triage_pr_with_store(repo_path, req, ask, socket.as_deref(), deadline, store)
}

/// Testable entry point with explicit advisor toggle, socket path, and deadline
/// (no caller-record store).
pub fn triage_pr_with_options(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
    ask_advisor: bool,
    socket: Option<&Path>,
    deadline: Duration,
) -> Result<PrTriageReport, CommandError> {
    triage_pr_with_store(repo_path, req, ask_advisor, socket, deadline, None)
}

/// Testable entry point with explicit advisor toggle, socket path, deadline,
/// and optional held-out caller-record store.
pub(super) fn triage_pr_with_store(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
    ask_advisor: bool,
    socket: Option<&Path>,
    deadline: Duration,
    store: Option<&Store>,
) -> Result<PrTriageReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let (diff, base_oid, head_oid) = collect_diff_scope(repo_path, &repo, req)?;
    let changed_paths: Vec<String> = diff.files.iter().map(|file| file.path.clone()).collect();
    let collisions = collect_collisions(repo_path, &changed_paths);
    let local_pr_refs =
        crate::github::orchestrate::discover_local_pr_refs(&repo).unwrap_or_default();
    let mut peer_diff_cache = BTreeMap::new();
    let stack_conflicts = collect_stack_conflicts(
        &repo,
        &changed_paths,
        base_oid.as_deref(),
        head_oid.as_deref(),
        req.pr_number,
        &local_pr_refs,
        &mut peer_diff_cache,
    );
    let impact = collect_impact_with_limit(repo_path, &changed_paths, MAX_IMPACT_FILES);
    let (deterministic_risk, reasons) =
        compute_deterministic_risk(&diff, &collisions, &stack_conflicts, &impact);

    let record_id = if ask_advisor || store.is_some() {
        match record::new_record_id() {
            Ok(id) => Some(id),
            Err(error) => {
                log::warn!(target: "lappi", "no pr_triage record id could be drawn: {error}");
                None
            }
        }
    } else {
        None
    };

    let (outcome, latency_ms, advisor) = if !ask_advisor {
        let outcome = Outcome::NotAsked {
            reason: NotAskedReason::Disabled,
        };
        let advisor = PrTriageAdvisor {
            enabled: false,
            status: "disabled".to_string(),
            reason: Some(NotAskedReason::Disabled.as_str().to_string()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms: None,
        };
        (outcome, None, advisor)
    } else {
        let context_bytes = build_redacted_advisor_context(
            &deterministic_risk,
            &reasons,
            &diff,
            &collisions,
            &stack_conflicts,
            &impact,
        );
        let (outcome, latency_ms) =
            ask_pr_triage_outcome(socket, deadline, &context_bytes, record_id.as_deref());
        let advisor = advisor_from_outcome(&outcome, latency_ms);
        (outcome, latency_ms, advisor)
    };

    let generated_at = now_rfc3339();
    if let (Some(store), Some(id)) = (store, record_id.as_deref()) {
        record_pr_triage_decision(
            store,
            repo_path,
            req.pr_number,
            &PrTriageDecisionInput {
                record_id: id,
                created_at: &generated_at,
                deterministic_risk: &deterministic_risk,
                advisory_label: advisor.advisory_label.as_deref(),
                stack_conflict_label: advisor.stack_conflict_label.as_deref(),
                reviewer_route_label: advisor.reviewer_route_label.as_deref(),
                diff: &diff,
                collisions: &collisions,
                stack_conflicts: &stack_conflicts,
                impact: &impact,
                outcome: &outcome,
                latency_ms,
            },
        );
    }

    Ok(PrTriageReport {
        deterministic_risk,
        reasons,
        diff,
        collisions,
        stack_conflicts,
        impact,
        advisor,
        generated_at,
    })
}

/// Runs budgeted local batch triage across open pull requests using local refs
/// only (zero network calls). Caps total PR count, wall-clock duration, and
/// DevMap impact queries so the UI list never stalls.
pub fn triage_pr_batch(
    repo_path: &str,
    prs: &[PrTriageBatchItemInput],
) -> Result<PrTriageBatchReport, CommandError> {
    triage_pr_batch_with_budget(repo_path, prs, BATCH_WALL_BUDGET, MAX_BATCH_IMPACT_QUERIES)
}

/// Testable budgeted batch triage entry point with explicit wall-clock and
/// DevMap impact query budgets.
///
/// Gated by `record_caller_data` and `LAPPI_COLLECT=0`, never consults the
/// local `qd` Unix socket, and records decision lines plus disk-backed pending
/// index entries only for items that finish before `wall_budget` expires.
pub fn triage_pr_batch_with_budget(
    repo_path: &str,
    prs: &[PrTriageBatchItemInput],
    wall_budget: Duration,
    max_impact_queries: usize,
) -> Result<PrTriageBatchReport, CommandError> {
    let settings = crate::tool_config::lappi_settings();
    let forced_off = record::collect_forced_off();
    triage_pr_batch_gated(
        repo_path,
        prs,
        wall_budget,
        max_impact_queries,
        &settings,
        forced_off,
        super::default_store,
    )
}

/// [`triage_pr_batch_with_budget`] with settings, `LAPPI_COLLECT=0` override,
/// and store resolver passed in so tests can verify that disabled recording
/// never opens or writes to the caller-record store.
pub(super) fn triage_pr_batch_gated<'a>(
    repo_path: &str,
    prs: &[PrTriageBatchItemInput],
    wall_budget: Duration,
    max_impact_queries: usize,
    settings: &crate::tool_config::LappiSettings,
    collect_forced_off: bool,
    open_store: impl FnOnce() -> Option<&'a Store>,
) -> Result<PrTriageBatchReport, CommandError> {
    let store = if settings.record_caller_data && !collect_forced_off {
        open_store()
    } else {
        None
    };
    triage_pr_batch_with_store(repo_path, prs, wall_budget, max_impact_queries, store)
}

/// Testable budgeted batch triage entry point with an explicit optional
/// held-out caller-record store. Never consults the local `qd` Unix socket.
pub(super) fn triage_pr_batch_with_store(
    repo_path: &str,
    prs: &[PrTriageBatchItemInput],
    wall_budget: Duration,
    max_impact_queries: usize,
    store: Option<&Store>,
) -> Result<PrTriageBatchReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let started = Instant::now();
    let generated_at = now_rfc3339();

    if prs.is_empty() {
        return Ok(PrTriageBatchReport {
            items: Vec::new(),
            triaged_count: 0,
            budget_exhausted: false,
            truncated: false,
            elapsed_ms: 0,
            generated_at,
            duplicate_clusters: Vec::new(),
        });
    }

    let truncated = prs.len() > MAX_BATCH_PRS;
    let slice = &prs[..prs.len().min(MAX_BATCH_PRS)];

    // Scan repo-wide local signals once for the whole batch.
    let local_pr_refs =
        crate::github::orchestrate::discover_local_pr_refs(&repo).unwrap_or_default();
    let repo_collision_risk = crate::insights::collision_risk(repo_path);
    let mut peer_diff_cache: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();

    let mut remaining_impact_queries = max_impact_queries;
    let mut items = Vec::with_capacity(slice.len());
    let mut dedup_candidates: Vec<DiffCandidate> = Vec::with_capacity(slice.len());
    let mut triaged_count: u32 = 0;
    let mut budget_exhausted = false;
    let mut pending_to_register: Vec<(String, String)> = Vec::new();
    let batch_outcome = Outcome::NotAsked {
        reason: NotAskedReason::Disabled,
    };

    for pr in slice {
        if started.elapsed() >= wall_budget {
            budget_exhausted = true;
            items.push(PrTriageBatchEntry {
                number: pr.number,
                head_oid: pr.head_oid.clone(),
                deterministic_risk: "unknown".to_string(),
                reasons: vec![
                    "Local batch triage time budget reached; open PR details to triage on demand."
                        .to_string(),
                ],
                diff_source: "budget_exhausted".to_string(),
                file_count: 0,
                additions: 0,
                deletions: 0,
                overlapping_pr_files: 0,
                stack_conflict_prs: 0,
                stack_conflict_files: 0,
                impact_available: false,
                total_impacted_files: 0,
                total_impacted_edges: 0,
                budget_exhausted: true,
                advisor_status: "not_asked".to_string(),
                advisory_label: None,
                duplicate_of: None,
                duplicate_match_kind: None,
            });
            continue;
        }

        let req = PrTriageRequest {
            pr_number: Some(pr.number),
            base_ref: pr.base_ref.as_deref(),
            head_ref: pr.head_ref.as_deref(),
            head_oid: pr.head_oid.as_deref(),
            paths: None,
        };
        let (diff, base_oid, head_oid) = collect_diff_scope(repo_path, &repo, &req)?;
        let changed_paths: Vec<String> = diff.files.iter().map(|file| file.path.clone()).collect();
        let collisions = filter_collisions(&repo_collision_risk, &changed_paths);
        let stack_conflicts = collect_stack_conflicts(
            &repo,
            &changed_paths,
            base_oid.as_deref(),
            head_oid.as_deref(),
            Some(pr.number),
            &local_pr_refs,
            &mut peer_diff_cache,
        );
        let impact_limit = remaining_impact_queries.min(MAX_IMPACT_FILES);
        let impact = if impact_limit == 0 && !changed_paths.is_empty() {
            PrTriageImpactSummary {
                available: false,
                reason: Some("batch impact query budget reached".to_string()),
                checked_files: 0,
                skipped_files: u32::try_from(changed_paths.len()).unwrap_or(u32::MAX),
                total_impacted_edges: 0,
                total_impacted_files: 0,
                items: Vec::new(),
            }
        } else {
            let summary = collect_impact_with_limit(repo_path, &changed_paths, impact_limit);
            remaining_impact_queries =
                remaining_impact_queries.saturating_sub(summary.checked_files as usize);
            summary
        };
        let (deterministic_risk, reasons) =
            compute_deterministic_risk(&diff, &collisions, &stack_conflicts, &impact);
        if let Some(store) = store {
            match record::new_record_id() {
                Ok(id) => {
                    let input = PrTriageDecisionInput {
                        record_id: &id,
                        created_at: &generated_at,
                        deterministic_risk: &deterministic_risk,
                        advisory_label: None,
                        stack_conflict_label: None,
                        reviewer_route_label: None,
                        diff: &diff,
                        collisions: &collisions,
                        stack_conflicts: &stack_conflicts,
                        impact: &impact,
                        outcome: &batch_outcome,
                        latency_ms: None,
                    };
                    if let Some(Appended::Written) = append_pr_triage_decision_line(store, &input) {
                        if pr.number > 0 {
                            pending_to_register.push((pr_pending_key(repo_path, pr.number), id));
                        }
                    }
                }
                Err(error) => {
                    log::warn!(target: "lappi", "no pr_triage record id could be drawn: {error}");
                }
            }
        }
        if let (Some(ref base_rev), Some(ref head_rev)) = (&base_oid, &head_oid) {
            dedup_candidates.push(DiffCandidate {
                id: pr.number.to_string(),
                base_rev: base_rev.clone(),
                head_rev: head_rev.clone(),
            });
        }
        triaged_count = triaged_count.saturating_add(1);
        items.push(PrTriageBatchEntry {
            number: pr.number,
            head_oid: pr.head_oid.clone().or(head_oid),
            deterministic_risk,
            reasons,
            diff_source: diff.source,
            file_count: diff.file_count,
            additions: diff.additions,
            deletions: diff.deletions,
            overlapping_pr_files: collisions.overlapping_pr_files,
            stack_conflict_prs: stack_conflicts.conflicting_prs,
            stack_conflict_files: stack_conflicts.overlapping_files,
            impact_available: impact.available,
            total_impacted_files: impact.total_impacted_files,
            total_impacted_edges: impact.total_impacted_edges,
            budget_exhausted: false,
            advisor_status: "not_asked".to_string(),
            advisory_label: None,
            duplicate_of: None,
            duplicate_match_kind: None,
        });
    }

    let duplicate_clusters = attach_triage_duplicate_clusters(&repo, &dedup_candidates, &mut items);

    if let Some(store) = store {
        if !pending_to_register.is_empty() {
            match store
                .pending_index()
                .remember_many(&pending_to_register, record::now_epoch_secs())
            {
                Ok(true) => super::log_failure(
                    store,
                    "pr triage pending index was corrupt and has been reset",
                ),
                Ok(false) => {}
                Err(error) => super::log_failure(store, &error.to_string()),
            }
        }
    }

    Ok(PrTriageBatchReport {
        items,
        triaged_count,
        budget_exhausted,
        truncated,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        generated_at,
        duplicate_clusters,
    })
}

fn attach_triage_duplicate_clusters(
    repo: &Path,
    candidates: &[DiffCandidate],
    items: &mut [PrTriageBatchEntry],
) -> Vec<DedupCluster> {
    if candidates.len() < 2 {
        return Vec::new();
    }
    let Ok(report) = cluster_diff_candidates(repo, candidates, DEFAULT_TYPE3_THRESHOLD) else {
        return Vec::new();
    };
    let mut all_clusters =
        Vec::with_capacity(report.deterministic_clusters.len() + report.advisory_clusters.len());
    for mut cluster in report
        .deterministic_clusters
        .into_iter()
        .chain(report.advisory_clusters.into_iter())
    {
        cluster
            .member_ids
            .sort_by_key(|id| id.parse::<u64>().unwrap_or(u64::MAX));
        if let Some(first) = cluster.member_ids.first() {
            cluster.canonical_id = first.clone();
        }
        let canonical_num = cluster.canonical_id.parse::<u64>().ok();
        if let Some(canon) = canonical_num {
            for member_id in cluster.member_ids.iter().skip(1) {
                if let Ok(member_num) = member_id.parse::<u64>() {
                    if let Some(entry) = items.iter_mut().find(|e| e.number == member_num) {
                        let should_set = match entry.duplicate_match_kind {
                            None => true,
                            Some(prev) => !prev.is_deterministic() && cluster.deterministic,
                        };
                        if should_set {
                            entry.duplicate_of = Some(canon);
                            entry.duplicate_match_kind = Some(cluster.match_kind);
                        }
                    }
                }
            }
        }
        all_clusters.push(cluster);
    }
    all_clusters
}

fn pr_pending_key(repo_path: &str, pr_number: u64) -> String {
    format!("{}#{pr_number}", super::repo_key(repo_path))
}

fn append_pr_triage_decision_line(
    store: &Store,
    input: &PrTriageDecisionInput<'_>,
) -> Option<Appended> {
    let line = match record::pr_triage_decision_line(input) {
        Ok(line) => line,
        Err(error) => {
            super::log_failure(store, &error.to_string());
            return None;
        }
    };
    super::append(store, input.created_at, &line)
}

fn record_pr_triage_decision(
    store: &Store,
    repo_path: &str,
    pr_number: Option<u64>,
    input: &PrTriageDecisionInput<'_>,
) -> Option<Appended> {
    let appended = append_pr_triage_decision_line(store, input)?;
    if appended == Appended::Written {
        if let Some(number) = pr_number.filter(|&n| n > 0) {
            match store.pending_index().remember(
                &pr_pending_key(repo_path, number),
                input.record_id.to_string(),
                record::now_epoch_secs(),
            ) {
                Ok(true) => super::log_failure(
                    store,
                    "pr triage pending index was corrupt and has been reset",
                ),
                Ok(false) => {}
                Err(error) => super::log_failure(store, &error.to_string()),
            }
        }
    }
    Some(appended)
}

fn observed_from_pr_action(action: &PrAction) -> Option<PrTriageObservedAction> {
    match action {
        PrAction::Review {
            number, verdict, ..
        } => Some(PrTriageObservedAction::Review {
            pr_number: *number,
            verdict: *verdict,
        }),
        PrAction::Merge {
            number,
            method,
            delete_branch,
            override_preflight,
            ..
        } => Some(PrTriageObservedAction::Merge {
            pr_number: *number,
            method: *method,
            delete_branch: *delete_branch,
            override_preflight: *override_preflight,
        }),
        PrAction::Create { .. }
        | PrAction::Comment { .. }
        | PrAction::ToggleChecklistItem { .. }
        | PrAction::ReplyThread { .. }
        | PrAction::ResolveThread { .. }
        | PrAction::Ready { .. }
        | PrAction::Edit { .. }
        | PrAction::Close { .. }
        | PrAction::Reopen { .. }
        | PrAction::UpdateBranch { .. }
        | PrAction::EnableAutoMerge { .. }
        | PrAction::DisableAutoMerge { .. }
        | PrAction::SetFileViewed { .. } => None,
    }
}

/// Production hook for pull request review/merge outcomes: pairs a completed
/// `PrAction::Review` or `PrAction::Merge` with its triaged decision record
/// when caller recording is enabled. Never fails the PR action.
pub fn record_pr_triage_outcome(repo_path: &str, action: &PrAction) {
    let Some(observed) = observed_from_pr_action(action) else {
        return;
    };
    record_pr_triage_observed_action(repo_path, &observed);
}

/// Production hook for structured PR triage outcomes (including bulk plan
/// merges and duplicate closures): pairs the completed mutation with its
/// triaged decision record when caller recording is enabled. Never fails the
/// PR action.
pub fn record_pr_triage_observed_action(repo_path: &str, observed: &PrTriageObservedAction) {
    record_pr_outcome_gated(
        &crate::tool_config::lappi_settings(),
        record::collect_forced_off(),
        super::default_store,
        || Store::default_dir().map(|dir| PendingIndex::for_store_dir(&dir)),
        repo_path,
        observed,
    );
}

/// [`record_pr_triage_observed_action`] with settings, `LAPPI_COLLECT=0`
/// override, store lookup, and pending index resolver passed in for testing.
pub(super) fn record_pr_outcome_gated<'a>(
    settings: &crate::tool_config::LappiSettings,
    collect_forced_off: bool,
    open_store: impl FnOnce() -> Option<&'a Store>,
    resolve_pending: impl FnOnce() -> Option<PendingIndex>,
    repo_path: &str,
    observed: &PrTriageObservedAction,
) -> Option<Appended> {
    let store = if settings.record_caller_data && !collect_forced_off {
        open_store()
    } else {
        None
    };
    let pending = store.map(Store::pending_index).or_else(resolve_pending)?;
    observe_pr_observed_action(
        store,
        &pending,
        repo_path,
        observed,
        record::now_epoch_secs(),
    )
}

/// Writes the outcome line for a pull request's pending triage decision, if any.
///
/// Consumes the pending entry even when recording is off so a later opt-in
/// cannot pair a future action with a stale triage decision.
///
/// Test-only: production records outcomes through `record_pr_triage_outcome`,
/// which reaches `observe_pr_observed_action` behind the recording gate.
#[cfg(all(test, unix))]
pub(super) fn observe_pr_action(
    store: Option<&Store>,
    pending: &PendingIndex,
    repo_path: &str,
    action: &PrAction,
) -> Option<Appended> {
    let observed = observed_from_pr_action(action)?;
    observe_pr_observed_action(
        store,
        pending,
        repo_path,
        &observed,
        record::now_epoch_secs(),
    )
}

/// Writes the outcome line for a structured [`PrTriageObservedAction`] using
/// the disk-backed pending index, consuming any matching entry even when
/// recording is off.
pub(crate) fn observe_pr_observed_action(
    store: Option<&Store>,
    pending: &PendingIndex,
    repo_path: &str,
    observed: &PrTriageObservedAction,
    now_epoch_secs: u64,
) -> Option<Appended> {
    let pr_number = match observed {
        PrTriageObservedAction::Review { pr_number, .. }
        | PrTriageObservedAction::Merge { pr_number, .. }
        | PrTriageObservedAction::CloseDuplicate { pr_number, .. } => *pr_number,
    };
    let record_id = match pending.take(&pr_pending_key(repo_path, pr_number), now_epoch_secs) {
        Ok(Some(id)) => id,
        Ok(None) => return None,
        Err(error) => {
            if let Some(store) = store {
                super::log_failure(store, &error.to_string());
            } else {
                log::warn!(target: "lappi", "pr triage pending index read failed: {error}");
            }
            return None;
        }
    };
    let store = store?;
    let created_at = now_rfc3339();
    let line = match record::pr_triage_outcome_line(&record_id, &created_at, observed) {
        Ok(line) => line,
        Err(error) => {
            super::log_failure(store, &error.to_string());
            return None;
        }
    };
    super::append(store, &created_at, &line)
}

fn ask_pr_triage_outcome(
    socket: Option<&Path>,
    deadline: Duration,
    context: &[u8],
    record_id: Option<&str>,
) -> (Outcome, Option<u64>) {
    let Some(record_id) = record_id else {
        return (
            Outcome::NotAsked {
                reason: NotAskedReason::NoRecordId,
            },
            None,
        );
    };
    let line = match request::pr_triage_request(context, record_id) {
        Ok(line) => line,
        Err(reason) => return (Outcome::NotAsked { reason }, None),
    };
    let started = Instant::now();
    let slots = request::pr_triage_slots();
    let outcome = match socket {
        Some(path) => client::ask_for_slots(path, &line, &slots, deadline),
        None => Outcome::Unavailable {
            reason: UnavailableReason::SocketNotFound,
        },
    };
    let latency_ms = outcome
        .asked()
        .then(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    (outcome, latency_ms)
}

/// Consults the local `qd` Unix socket with canonical `pr.triage.v1` and maps
/// every [`Outcome`] cleanly into [`PrTriageAdvisor`] via
/// [`dc_lappi::parse_pr_triage_result`] without returning errors.
pub fn consult_pr_triage_advisor(
    enabled: bool,
    socket: Option<&Path>,
    deadline: Duration,
    context: &[u8],
) -> PrTriageAdvisor {
    if !enabled {
        return PrTriageAdvisor {
            enabled: false,
            status: "disabled".to_string(),
            reason: Some(NotAskedReason::Disabled.as_str().to_string()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms: None,
        };
    }

    let record_id = record::new_record_id().ok();
    let (outcome, latency_ms) =
        ask_pr_triage_outcome(socket, deadline, context, record_id.as_deref());
    advisor_from_outcome(&outcome, latency_ms)
}

fn advisor_from_outcome(outcome: &Outcome, latency_ms: Option<u64>) -> PrTriageAdvisor {
    let parsed = dc_lappi::parse_pr_triage_result(outcome);
    let backend = (!parsed.backend.is_empty()).then_some(parsed.backend);
    match outcome {
        Outcome::ModelAnswered { .. } => {
            if parsed.pass || parsed.reason == "model_escalated" {
                PrTriageAdvisor {
                    enabled: true,
                    status: "answered".to_string(),
                    reason: (!parsed.reason.is_empty()).then_some(parsed.reason),
                    advisory_label: Some(parsed.decision.to_string()),
                    stack_conflict_label: None,
                    reviewer_route_label: None,
                    backend,
                    latency_ms,
                }
            } else {
                PrTriageAdvisor {
                    enabled: true,
                    status: "abstained".to_string(),
                    reason: (!parsed.reason.is_empty()).then_some(parsed.reason),
                    advisory_label: None,
                    stack_conflict_label: None,
                    reviewer_route_label: None,
                    backend,
                    latency_ms,
                }
            }
        }
        Outcome::ModelAbstained { .. } => PrTriageAdvisor {
            enabled: true,
            status: "abstained".to_string(),
            reason: None,
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend,
            latency_ms,
        },
        Outcome::RequestRefused { kind } => PrTriageAdvisor {
            enabled: true,
            status: "refused".to_string(),
            reason: Some(kind.clone()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::BackendFailed { kind } => PrTriageAdvisor {
            enabled: true,
            status: "backend_failed".to_string(),
            reason: Some(kind.clone()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::Unavailable { reason } => PrTriageAdvisor {
            enabled: true,
            status: "unavailable".to_string(),
            reason: Some(reason.as_str().to_string()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::NotAsked { reason } => PrTriageAdvisor {
            enabled: true,
            status: "not_asked".to_string(),
            reason: Some(reason.as_str().to_string()),
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: None,
            latency_ms,
        },
    }
}

fn normalize_rel_path(path: &str) -> String {
    let trimmed = path.trim().trim_start_matches("./");
    trimmed.replace('\\', "/")
}

fn resolve_local_ref(
    repo: &Path,
    raw: Option<&str>,
    head_oid: Option<&str>,
    pr_number: Option<u64>,
) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(oid) = head_oid
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.starts_with('-'))
    {
        candidates.push(oid.to_string());
    }
    if let Some(number) = pr_number.filter(|&n| n > 0) {
        candidates.push(format!("{PR_REF_PREFIX}{number}/head"));
        candidates.push(format!("{LEGACY_PR_REF_PREFIX}{number}"));
    }
    if let Some(trimmed) = raw
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.starts_with('-'))
    {
        candidates.push(trimmed.to_string());
        candidates.push(format!("refs/remotes/origin/{trimmed}"));
    }
    for candidate in candidates {
        // Append `^{commit}` so a raw 40-char SHA only resolves when the commit
        // object actually exists in the local Git object database.
        let commit_spec = format!("{candidate}^{{commit}}");
        if let Ok(resolved) = git_text(repo, &["rev-parse", "--verify", "--quiet", &commit_spec]) {
            let oid = resolved.trim();
            if !oid.is_empty() {
                return Some(oid.to_string());
            }
        }
    }
    None
}

/// Local diff scope for `req`, plus the resolved base and head commit OIDs
/// (when they exist locally) so callers can compare peer PR refs against the
/// same base.
fn collect_diff_scope(
    repo_path: &str,
    repo: &Path,
    req: &PrTriageRequest<'_>,
) -> Result<(PrTriageDiffScope, Option<String>, Option<String>), CommandError> {
    let base_ref = req
        .base_ref
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let head_ref = req
        .head_ref
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let head_oid_input = req
        .head_oid
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let pr_number = req.pr_number.filter(|&n| n > 0);
    let has_head_target = head_ref.is_some() || head_oid_input.is_some() || pr_number.is_some();

    // 1. Prefer deterministic local branch/ref comparison when both refs exist locally.
    let effective_base = base_ref.or_else(|| has_head_target.then_some("HEAD"));
    let resolved_base =
        effective_base.and_then(|base| resolve_local_ref(repo, Some(base), None, None));
    let resolved_head = has_head_target
        .then(|| resolve_local_ref(repo, head_ref, head_oid_input, pr_number))
        .flatten();
    if let Some(base) = effective_base.filter(|_| has_head_target) {
        if let (Some(base_oid), Some(resolved_head_oid)) =
            (resolved_base.as_deref(), resolved_head.as_deref())
        {
            if let Ok(compare) =
                GitReader::get_compare_files(repo_path, base_oid, resolved_head_oid)
            {
                let total_count = u32::try_from(compare.files.len()).unwrap_or(u32::MAX);
                let mut total_additions: u32 = 0;
                let mut total_deletions: u32 = 0;
                let mut files = Vec::new();
                for entry in &compare.files {
                    let additions = u32::try_from(entry.additions).unwrap_or(u32::MAX);
                    let deletions = u32::try_from(entry.deletions).unwrap_or(u32::MAX);
                    total_additions = total_additions.saturating_add(additions);
                    total_deletions = total_deletions.saturating_add(deletions);
                    if files.len() < MAX_REPORT_FILES {
                        files.push(PrTriageDiffFile {
                            path: normalize_rel_path(&entry.path),
                            additions,
                            deletions,
                        });
                    }
                }
                let reported_head = head_ref
                    .map(str::to_string)
                    .or_else(|| pr_number.map(|n| format!("{PR_REF_PREFIX}{n}/head")))
                    .or_else(|| head_oid_input.map(str::to_string));
                return Ok((
                    PrTriageDiffScope {
                        source: "branch_diff".to_string(),
                        base_ref: Some(base.to_string()),
                        head_ref: reported_head,
                        file_count: total_count,
                        additions: total_additions,
                        deletions: total_deletions,
                        truncated: compare.truncated || compare.files.len() > MAX_REPORT_FILES,
                        files,
                    },
                    resolved_base,
                    resolved_head,
                ));
            }
        }
    }

    // 2. Fallback to caller-provided PR paths (e.g., already-loaded PR diff when refs aren't fetched).
    if let Some(raw_paths) = req.paths {
        let mut unique = BTreeSet::new();
        for path in raw_paths {
            let norm = normalize_rel_path(path);
            if !norm.is_empty() {
                unique.insert(norm);
            }
        }
        if !unique.is_empty() {
            let total_count = u32::try_from(unique.len()).unwrap_or(u32::MAX);
            let truncated = unique.len() > MAX_REPORT_FILES;
            let files = unique
                .into_iter()
                .take(MAX_REPORT_FILES)
                .map(|path| PrTriageDiffFile {
                    path,
                    additions: 0,
                    deletions: 0,
                })
                .collect();
            return Ok((
                PrTriageDiffScope {
                    source: "pr_paths".to_string(),
                    base_ref: base_ref.map(str::to_string),
                    head_ref: head_ref.map(str::to_string),
                    file_count: total_count,
                    additions: 0,
                    deletions: 0,
                    truncated,
                    files,
                },
                resolved_base,
                resolved_head,
            ));
        }
    }

    // 3. Fallback to local working-tree changes when triaging the active worktree.
    if base_ref.is_none() && !has_head_target {
        let status = GitReader::get_status_whole_tree_numstat(repo_path)?;
        let mut by_path: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for entry in status {
            let norm = normalize_rel_path(&entry.path);
            if norm.is_empty() {
                continue;
            }
            let additions = u32::try_from(entry.additions).unwrap_or(u32::MAX);
            let deletions = u32::try_from(entry.deletions).unwrap_or(u32::MAX);
            let slot = by_path.entry(norm).or_insert((0, 0));
            slot.0 = slot.0.saturating_add(additions);
            slot.1 = slot.1.saturating_add(deletions);
        }
        if !by_path.is_empty() {
            let total_count = u32::try_from(by_path.len()).unwrap_or(u32::MAX);
            let truncated = by_path.len() > MAX_REPORT_FILES;
            let mut total_additions: u32 = 0;
            let mut total_deletions: u32 = 0;
            let mut files = Vec::new();
            for (path, (additions, deletions)) in by_path {
                total_additions = total_additions.saturating_add(additions);
                total_deletions = total_deletions.saturating_add(deletions);
                if files.len() < MAX_REPORT_FILES {
                    files.push(PrTriageDiffFile {
                        path,
                        additions,
                        deletions,
                    });
                }
            }
            return Ok((
                PrTriageDiffScope {
                    source: "working_tree".to_string(),
                    base_ref: None,
                    head_ref: None,
                    file_count: total_count,
                    additions: total_additions,
                    deletions: total_deletions,
                    truncated,
                    files,
                },
                resolve_local_ref(repo, Some("HEAD"), None, None),
                None,
            ));
        }
    }

    Ok((
        PrTriageDiffScope {
            source: "empty".to_string(),
            base_ref: base_ref.map(str::to_string),
            head_ref: head_ref.map(str::to_string),
            file_count: 0,
            additions: 0,
            deletions: 0,
            truncated: false,
            files: Vec::new(),
        },
        resolved_base,
        resolved_head,
    ))
}

fn collect_collisions(repo_path: &str, changed_paths: &[String]) -> PrTriageCollisionSummary {
    let risk = crate::insights::collision_risk(repo_path);
    filter_collisions(&risk, changed_paths)
}

fn filter_collisions(
    risk: &crate::insights::CollisionRisk,
    changed_paths: &[String],
) -> PrTriageCollisionSummary {
    let path_set: BTreeSet<&str> = changed_paths.iter().map(String::as_str).collect();

    let mut matched = Vec::new();
    for item in &risk.items {
        let norm = normalize_rel_path(&item.path);
        let matches_pr = path_set.is_empty() || path_set.contains(norm.as_str());
        if !matches_pr {
            continue;
        }
        let mut branches = Vec::new();
        for party in &item.worktrees {
            if let Some(branch) = party.branch.as_deref().filter(|b| !b.is_empty()) {
                if !branches.iter().any(|existing| existing == branch) {
                    branches.push(branch.to_string());
                }
            }
        }
        matched.push(PrTriageCollisionItem {
            path: norm,
            worktree_count: u32::try_from(item.worktrees.len()).unwrap_or(u32::MAX),
            branches,
        });
    }
    matched.sort_by(|a, b| {
        b.worktree_count
            .cmp(&a.worktree_count)
            .then_with(|| a.path.cmp(&b.path))
    });
    let overlapping_pr_files = u32::try_from(matched.len()).unwrap_or(u32::MAX);
    let truncated = risk.truncated || matched.len() > MAX_REPORT_FILES;
    matched.truncate(MAX_REPORT_FILES);

    PrTriageCollisionSummary {
        scan_ok: risk.ok,
        scan_error: (!risk.error.is_empty()).then(|| risk.error.clone()),
        overlapping_pr_files,
        repo_overlapping_files: risk.overlapping_files,
        worktrees_involved: risk.worktrees_involved,
        scanned_worktrees: risk.scanned_worktrees,
        truncated,
        items: matched,
    }
}

/// The paths changed between two commits, or `None` when git could not say.
fn local_diff_paths(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    cache: &mut BTreeMap<(String, String), BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    let key = (base_oid.to_string(), head_oid.to_string());
    if let Some(existing) = cache.get(&key) {
        return Some(existing.clone());
    }
    let range = format!("{base_oid}...{head_oid}");
    let paths = git_text(repo, &["diff", "--name-only", &range])
        .ok()?
        .lines()
        .map(normalize_rel_path)
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>();
    cache.insert(key, paths.clone());
    Some(paths)
}

/// Overlap between this PR's changed paths and every other locally fetched PR
/// ref (`refs/waylode/pr/<n>/head`, `refs/remotes/pr/<n>`), each diffed against
/// the same base. Scans at most [`MAX_STACK_SCAN_PRS`] peers. A peer that git
/// could not compare is not counted as scanned and leaves the answer partial.
fn collect_stack_conflicts(
    repo: &Path,
    changed_paths: &[String],
    base_oid: Option<&str>,
    self_head_oid: Option<&str>,
    self_pr_number: Option<u64>,
    local_pr_refs: &BTreeMap<u64, (String, String)>,
    peer_diff_cache: &mut BTreeMap<(String, String), BTreeSet<String>>,
) -> PrTriageStackConflictSummary {
    if changed_paths.is_empty() || local_pr_refs.is_empty() {
        return PrTriageStackConflictSummary::default();
    }
    let Some(base_oid) = base_oid else {
        return PrTriageStackConflictSummary::default();
    };
    let path_set: BTreeSet<&str> = changed_paths.iter().map(String::as_str).collect();

    let mut scanned_prs: u32 = 0;
    let mut truncated = false;
    let mut all_overlapping_paths: BTreeSet<String> = BTreeSet::new();
    let mut items = Vec::new();

    for (&other_num, (ref_name, other_oid)) in local_pr_refs {
        if self_pr_number == Some(other_num) {
            continue;
        }
        if self_head_oid == Some(other_oid.as_str()) {
            continue;
        }
        if scanned_prs as usize >= MAX_STACK_SCAN_PRS {
            truncated = true;
            break;
        }
        let Some(peer_paths) = local_diff_paths(repo, base_oid, other_oid, peer_diff_cache) else {
            truncated = true;
            continue;
        };
        scanned_prs = scanned_prs.saturating_add(1);
        let mut overlap: Vec<String> = peer_paths
            .into_iter()
            .filter(|p| path_set.contains(p.as_str()))
            .collect();
        if overlap.is_empty() {
            continue;
        }
        overlap.sort();
        for p in &overlap {
            all_overlapping_paths.insert(p.clone());
        }
        let overlap_count = u32::try_from(overlap.len()).unwrap_or(u32::MAX);
        overlap.truncate(MAX_REPORT_FILES);
        items.push(PrTriageStackConflictItem {
            pr_number: other_num,
            ref_name: ref_name.clone(),
            overlapping_files: overlap_count,
            paths: overlap,
        });
    }

    items.sort_by(|a, b| {
        b.overlapping_files
            .cmp(&a.overlapping_files)
            .then_with(|| a.pr_number.cmp(&b.pr_number))
    });

    PrTriageStackConflictSummary {
        scanned_prs,
        conflicting_prs: u32::try_from(items.len()).unwrap_or(u32::MAX),
        overlapping_files: u32::try_from(all_overlapping_paths.len()).unwrap_or(u32::MAX),
        truncated,
        items,
    }
}

fn collect_impact_with_limit(
    repo_path: &str,
    changed_paths: &[String],
    limit: usize,
) -> PrTriageImpactSummary {
    if changed_paths.is_empty() {
        return PrTriageImpactSummary {
            available: false,
            reason: Some("no local diff paths available for impact lookup".to_string()),
            checked_files: 0,
            skipped_files: 0,
            total_impacted_edges: 0,
            total_impacted_files: 0,
            items: Vec::new(),
        };
    }

    let mut checked_files: u32 = 0;
    let mut total_impacted_edges: u32 = 0;
    let mut unique_impacted_files: BTreeSet<String> = BTreeSet::new();
    let mut items = Vec::new();

    let cap = limit.min(MAX_IMPACT_FILES);
    let to_check = changed_paths.iter().take(cap);
    let skipped_files = u32::try_from(changed_paths.len().saturating_sub(cap)).unwrap_or(u32::MAX);

    for path in to_check {
        let resp = crate::codeintel::impact(repo_path, path, Some(IMPACT_TOKEN_BUDGET));
        if !resp.available {
            return PrTriageImpactSummary {
                available: false,
                reason: resp.reason,
                checked_files,
                skipped_files: u32::try_from(
                    changed_paths.len().saturating_sub(checked_files as usize),
                )
                .unwrap_or(u32::MAX),
                total_impacted_edges: 0,
                total_impacted_files: 0,
                items: Vec::new(),
            };
        }
        checked_files = checked_files.saturating_add(1);
        let mut per_file_targets: BTreeSet<String> = BTreeSet::new();
        for edge in &resp.items {
            if !edge.source_file.is_empty() && edge.source_file != *path {
                per_file_targets.insert(edge.source_file.clone());
                unique_impacted_files.insert(edge.source_file.clone());
            }
            if !edge.target_file.is_empty() && edge.target_file != *path {
                per_file_targets.insert(edge.target_file.clone());
                unique_impacted_files.insert(edge.target_file.clone());
            }
        }
        let edges = resp
            .total
            .max(u32::try_from(resp.items.len()).unwrap_or(u32::MAX));
        total_impacted_edges = total_impacted_edges.saturating_add(edges);
        if edges > 0 {
            items.push(PrTriageImpactItem {
                path: path.clone(),
                impacted_edges: edges,
                impacted_files: u32::try_from(per_file_targets.len()).unwrap_or(u32::MAX),
                truncated: resp.truncated,
            });
        }
    }

    items.sort_by(|a, b| {
        b.impacted_edges
            .cmp(&a.impacted_edges)
            .then_with(|| a.path.cmp(&b.path))
    });

    PrTriageImpactSummary {
        available: true,
        reason: None,
        checked_files,
        skipped_files,
        total_impacted_edges,
        total_impacted_files: u32::try_from(unique_impacted_files.len()).unwrap_or(u32::MAX),
        items,
    }
}

fn compute_deterministic_risk(
    diff: &PrTriageDiffScope,
    collisions: &PrTriageCollisionSummary,
    stack_conflicts: &PrTriageStackConflictSummary,
    impact: &PrTriageImpactSummary,
) -> (String, Vec<String>) {
    if diff.source == "empty" && diff.file_count == 0 {
        return (
            "unknown".to_string(),
            vec![
                "No local ref or diff paths available to inspect; fetch the pull request ref or open the Files tab to compute local risk.".to_string(),
            ],
        );
    }

    let mut reasons = Vec::new();
    let total_lines = diff.additions.saturating_add(diff.deletions);

    let mut level = "low";
    if collisions.overlapping_pr_files > 0 {
        level = "high";
        reasons.push(format!(
            "{} changed file(s) collide with active sibling worktrees.",
            collisions.overlapping_pr_files
        ));
    }
    if stack_conflicts.conflicting_prs > 0 {
        if stack_conflicts.conflicting_prs >= 2 || stack_conflicts.overlapping_files >= 2 {
            level = "high";
        } else if level == "low" {
            level = "medium";
        }
        let sample_prs: Vec<String> = stack_conflicts
            .items
            .iter()
            .take(4)
            .map(|item| format!("#{}", item.pr_number))
            .collect();
        reasons.push(format!(
            "Overlaps with {} locally fetched PR(s) ({}) across {} file(s).",
            stack_conflicts.conflicting_prs,
            sample_prs.join(", "),
            stack_conflicts.overlapping_files
        ));
    }
    if impact.available && impact.total_impacted_files >= 10 {
        level = "high";
        reasons.push(format!(
            "Code map impact spans {} dependent file(s) ({} edges).",
            impact.total_impacted_files, impact.total_impacted_edges
        ));
    } else if impact.available && impact.total_impacted_files >= 3 {
        if level == "low" {
            level = "medium";
        }
        reasons.push(format!(
            "Code map impact spans {} dependent file(s).",
            impact.total_impacted_files
        ));
    }
    if diff.file_count >= 25 || total_lines >= 1_000 {
        level = "high";
        reasons.push(format!(
            "Large diff scope ({} files, +{} / -{} lines).",
            diff.file_count, diff.additions, diff.deletions
        ));
    } else if diff.file_count >= 8 || total_lines >= 250 {
        if level == "low" {
            level = "medium";
        }
        reasons.push(format!(
            "Moderate diff scope ({} files, +{} / -{} lines).",
            diff.file_count, diff.additions, diff.deletions
        ));
    }
    if !collisions.scan_ok {
        if level == "low" {
            level = "medium";
        }
        reasons.push("Worktree collision scan was partial; verify sibling worktrees.".to_string());
    }
    if stack_conflicts.truncated {
        reasons.push(format!(
            "Compared with {} other locally fetched PR(s), not with all of them.",
            stack_conflicts.scanned_prs
        ));
    }
    if reasons.is_empty() {
        reasons.push(
            "No worktree collisions or high-impact blast radius detected locally.".to_string(),
        );
    }

    (level.to_string(), reasons)
}

/// Builds a bounded, redacted JSON summary for `gitpulse.pr_triage`.
///
/// Only structural triage facts (paths, line counts, collision counts, stack
/// conflict counts, impact counts, and deterministic reasons) are included —
/// never raw patch bodies — and every string passes
/// [`crate::ledger::redact::text`].
fn build_redacted_advisor_context(
    deterministic_risk: &str,
    reasons: &[String],
    diff: &PrTriageDiffScope,
    collisions: &PrTriageCollisionSummary,
    stack_conflicts: &PrTriageStackConflictSummary,
    impact: &PrTriageImpactSummary,
) -> Vec<u8> {
    let redact = |value: &str| crate::ledger::redact::text(value);
    let payload = serde_json::json!({
        "deterministic_risk": deterministic_risk,
        "reasons": reasons.iter().map(|r| redact(r)).collect::<Vec<_>>(),
        "diff": {
            "source": diff.source,
            "file_count": diff.file_count,
            "additions": diff.additions,
            "deletions": diff.deletions,
            "truncated": diff.truncated,
            "files": diff.files.iter().take(32).map(|f| serde_json::json!({
                "path": redact(&f.path),
                "additions": f.additions,
                "deletions": f.deletions,
            })).collect::<Vec<_>>(),
        },
        "collisions": {
            "scan_ok": collisions.scan_ok,
            "overlapping_pr_files": collisions.overlapping_pr_files,
            "worktrees_involved": collisions.worktrees_involved,
            "paths": collisions.items.iter().take(16).map(|item| redact(&item.path)).collect::<Vec<_>>(),
        },
        "stack_conflicts": {
            "scanned_prs": stack_conflicts.scanned_prs,
            "conflicting_prs": stack_conflicts.conflicting_prs,
            "overlapping_files": stack_conflicts.overlapping_files,
            "peers": stack_conflicts.items.iter().take(8).map(|item| serde_json::json!({
                "pr_number": item.pr_number,
                "overlapping_files": item.overlapping_files,
                "paths": item.paths.iter().take(8).map(|p| redact(p)).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        },
        "impact": {
            "available": impact.available,
            "checked_files": impact.checked_files,
            "total_impacted_edges": impact.total_impacted_edges,
            "total_impacted_files": impact.total_impacted_files,
            "items": impact.items.iter().take(16).map(|item| serde_json::json!({
                "path": redact(&item.path),
                "impacted_edges": item.impacted_edges,
                "impacted_files": item.impacted_files,
            })).collect::<Vec<_>>(),
        }
    });

    let mut bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
    if bytes.len() > MAX_TRIAGE_CONTEXT_BYTES {
        let minimal = serde_json::json!({
            "deterministic_risk": deterministic_risk,
            "file_count": diff.file_count,
            "overlapping_pr_files": collisions.overlapping_pr_files,
            "stack_conflicting_prs": stack_conflicts.conflicting_prs,
            "total_impacted_files": impact.total_impacted_files,
            "truncated": true,
        });
        bytes = serde_json::to_vec(&minimal).unwrap_or_else(|_| b"{}".to_vec());
    }
    bytes
}

#[cfg(test)]
mod stack_scan_tests {
    use super::*;
    use crate::test_support::{git_in, git_repo, git_stdout, write};

    /// Git has no such commit as the peer's, so whether the two pull requests
    /// share a file is not known. That is not the same as sharing none.
    #[test]
    fn a_peer_that_could_not_be_compared_leaves_the_scan_partial() {
        let dir = git_repo();
        let repo = dir.path();
        write(repo, "a.txt", "a\n");
        git_in(repo, &["add", "a.txt"]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base = git_stdout(repo, &["rev-parse", "HEAD"]).trim().to_string();
        let peers = BTreeMap::from([(7u64, ("refs/pr/7".to_string(), "1".repeat(40)))]);
        let changed = ["a.txt".to_string()];

        let summary = collect_stack_conflicts(
            repo,
            &changed,
            Some(&base),
            None,
            Some(1),
            &peers,
            &mut BTreeMap::new(),
        );
        assert!(summary.truncated);
        assert_eq!(summary.scanned_prs, 0);
        assert_eq!(summary.conflicting_prs, 0);
    }

    #[test]
    fn triage_pr_batch_groups_duplicate_prs_with_match_kinds() {
        let dir = git_repo();
        let repo = dir.path();
        crate::test_support::trust_repo(repo);
        write(
            repo,
            "calc.rs",
            "pub fn compute(values: &[i64]) -> i64 {\n    0\n}\n",
        );
        git_in(repo, &["add", "calc.rs"]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base = git_stdout(repo, &["rev-parse", "HEAD"]).trim().to_string();

        let body_a = r#"pub fn compute(values: &[i64]) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2;
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        let body_a_commented = r#"// Equivalent PR with comments & whitespace
pub fn compute(
    values: &[i64]
) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2; // double
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        let body_renamed = r#"pub fn compute(items: &[i64]) -> i64 {
    let mut acc = 0;
    for &elem in items {
        if elem > 99 {
            acc += elem * 3;
        } else if elem > 0 {
            acc += elem + 5;
        } else {
            acc -= elem;
        }
    }
    acc
}
"#;

        let commit_pr = |branch: &str, src: &str| -> String {
            git_in(repo, &["checkout", "-q", "-B", branch, &base]);
            write(repo, "calc.rs", src);
            git_in(repo, &["add", "calc.rs"]);
            git_in(repo, &["commit", "-q", "-m", branch]);
            let sha = git_stdout(repo, &["rev-parse", "HEAD"]).trim().to_string();
            git_in(repo, &["checkout", "-q", "main"]);
            sha
        };

        let sha10 = commit_pr("pr-10", body_a);
        let sha11 = commit_pr("pr-11", body_a);
        let sha12 = commit_pr("pr-12", body_a_commented);
        let sha13 = commit_pr("pr-13", body_renamed);

        let inputs = vec![
            PrTriageBatchItemInput {
                number: 10,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha10),
            },
            PrTriageBatchItemInput {
                number: 11,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha11),
            },
            PrTriageBatchItemInput {
                number: 12,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha12),
            },
            PrTriageBatchItemInput {
                number: 13,
                base_ref: Some(base),
                head_ref: None,
                head_oid: Some(sha13),
            },
        ];

        let report = triage_pr_batch_with_store(
            &repo.to_string_lossy(),
            &inputs,
            Duration::from_secs(10),
            0,
            None,
        )
        .expect("batch triage report");

        let det = report
            .duplicate_clusters
            .iter()
            .find(|c| c.deterministic)
            .expect("deterministic cluster");
        assert_eq!(det.match_kind, DedupMatchKind::Type1Exact);
        assert_eq!(det.canonical_id, "10");
        assert_eq!(det.member_ids, vec!["10", "11", "12"]);

        let adv = report
            .duplicate_clusters
            .iter()
            .find(|c| !c.deterministic)
            .expect("advisory Type-2 cluster");
        assert_eq!(adv.match_kind, DedupMatchKind::Type2Structural);
        assert_eq!(adv.canonical_id, "10");
        assert_eq!(adv.member_ids, vec!["10", "13"]);

        let entry12 = report.items.iter().find(|e| e.number == 12).unwrap();
        assert_eq!(entry12.duplicate_of, Some(10));
        assert_eq!(
            entry12.duplicate_match_kind,
            Some(DedupMatchKind::Type1Exact)
        );

        let entry13 = report.items.iter().find(|e| e.number == 13).unwrap();
        assert_eq!(entry13.duplicate_of, Some(10));
        assert_eq!(
            entry13.duplicate_match_kind,
            Some(DedupMatchKind::Type2Structural)
        );
    }
}
