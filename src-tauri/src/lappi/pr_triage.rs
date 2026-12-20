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
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_reader::GitReader;
use crate::ipc_error::CommandError;

use super::client::{self, NotAskedReason, Outcome, UnavailableReason};
use super::record::{Pending, Store};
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
    /// Deterministic local risk level: `"unknown"` | `"low"` | `"medium"` | `"high"`.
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
}

/// Result of a budgeted local batch PR triage pass (zero network calls).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageBatchReport {
    pub items: Vec<PrTriageBatchEntry>,
    pub triaged_count: u32,
    pub budget_exhausted: bool,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub generated_at: String,
}

/// Runs deterministic local PR triage, optionally consults the local Lappi
/// Unix socket when `ask_on_pr_triage` is enabled, and writes a local
/// `gitpulse.pr_triage` caller record when `record_caller_data` is enabled and
/// `LAPPI_COLLECT` is not `0`.
pub fn triage_pr(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
) -> Result<PrTriageReport, CommandError> {
    let settings = crate::tool_config::lappi_settings();
    let socket = settings
        .ask_on_pr_triage
        .then(client::socket_path)
        .flatten();
    let recording = settings.record_caller_data && !record::collect_forced_off();
    let store = if recording {
        super::default_store()
    } else {
        None
    };
    triage_pr_with_recording(
        repo_path,
        req,
        settings.ask_on_pr_triage,
        socket.as_deref(),
        ASK_DEADLINE,
        store,
        super::pr_triage_pending(),
    )
}

/// Testable entry point with explicit advisor toggle, socket path, and deadline.
pub fn triage_pr_with_options(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
    ask_advisor: bool,
    socket: Option<&Path>,
    deadline: Duration,
) -> Result<PrTriageReport, CommandError> {
    triage_pr_with_recording(
        repo_path,
        req,
        ask_advisor,
        socket,
        deadline,
        None,
        super::pr_triage_pending(),
    )
}

/// Full testable entry point with explicit advisor and caller-record store controls.
pub fn triage_pr_with_recording(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
    ask_advisor: bool,
    socket: Option<&Path>,
    deadline: Duration,
    store: Option<&Store>,
    pending: &Mutex<Pending>,
) -> Result<PrTriageReport, CommandError> {
    let repo = validate_repo(repo_path)?;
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

    let context_bytes = ask_advisor.then(|| {
        build_redacted_advisor_context(
            &deterministic_risk,
            &reasons,
            &diff,
            &collisions,
            &stack_conflicts,
            &impact,
        )
    });

    let (advisor, outcome, latency_ms, record_id) = match context_bytes.as_deref() {
        Some(bytes) => consult_pr_triage_advisor_with_outcome(true, socket, deadline, bytes),
        None => (
            PrTriageAdvisor {
                enabled: false,
                status: "disabled".to_string(),
                reason: Some(NotAskedReason::Disabled.as_str().to_string()),
                advisory_label: None,
                stack_conflict_label: None,
                reviewer_route_label: None,
                backend: None,
                latency_ms: None,
            },
            Outcome::NotAsked {
                reason: NotAskedReason::Disabled,
            },
            None,
            store.and_then(|_| record::new_record_id().ok()),
        ),
    };

    let generated_at = now_rfc3339();
    if let (Some(store), Some(id)) = (store, record_id.as_deref()) {
        let facts = record::PrTriageFacts {
            diff_source: diff.source.clone(),
            file_count: diff.file_count,
            additions: diff.additions,
            deletions: diff.deletions,
            diff_truncated: diff.truncated,
            collision_scan_ok: collisions.scan_ok,
            overlapping_pr_files: collisions.overlapping_pr_files,
            worktrees_involved: collisions.worktrees_involved,
            stack_scanned_prs: stack_conflicts.scanned_prs,
            stack_conflicting_prs: stack_conflicts.conflicting_prs,
            stack_overlapping_files: stack_conflicts.overlapping_files,
            impact_available: impact.available,
            total_impacted_files: impact.total_impacted_files,
            total_impacted_edges: impact.total_impacted_edges,
        };
        let _ = super::record_pr_triage_decision(
            store,
            pending,
            repo_path,
            req.pr_number,
            &record::PrTriageDecisionInput {
                record_id: id,
                created_at: &generated_at,
                facts: &facts,
                deterministic_risk: &deterministic_risk,
                advisory_label: advisor.advisory_label.as_deref(),
                stack_conflict_label: advisor.stack_conflict_label.as_deref(),
                reviewer_route_label: advisor.reviewer_route_label.as_deref(),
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
pub fn triage_pr_batch_with_budget(
    repo_path: &str,
    prs: &[PrTriageBatchItemInput],
    wall_budget: Duration,
    max_impact_queries: usize,
) -> Result<PrTriageBatchReport, CommandError> {
    let repo = validate_repo(repo_path)?;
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
    let mut triaged_count: u32 = 0;
    let mut budget_exhausted = false;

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
        });
    }

    Ok(PrTriageBatchReport {
        items,
        triaged_count,
        budget_exhausted,
        truncated,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        generated_at,
    })
}

/// Consults the local `qd` Unix socket with `gitpulse.pr_triage` and maps every
/// [`Outcome`] cleanly into [`PrTriageAdvisor`] without returning errors.
pub fn consult_pr_triage_advisor(
    enabled: bool,
    socket: Option<&Path>,
    deadline: Duration,
    context: &[u8],
) -> PrTriageAdvisor {
    consult_pr_triage_advisor_with_outcome(enabled, socket, deadline, context).0
}

fn consult_pr_triage_advisor_with_outcome(
    enabled: bool,
    socket: Option<&Path>,
    deadline: Duration,
    context: &[u8],
) -> (PrTriageAdvisor, Outcome, Option<u64>, Option<String>) {
    if !enabled {
        let outcome = Outcome::NotAsked {
            reason: NotAskedReason::Disabled,
        };
        return (
            PrTriageAdvisor {
                enabled: false,
                status: "disabled".to_string(),
                reason: Some(NotAskedReason::Disabled.as_str().to_string()),
                advisory_label: None,
                stack_conflict_label: None,
                reviewer_route_label: None,
                backend: None,
                latency_ms: None,
            },
            outcome,
            None,
            None,
        );
    }

    let record_id = match record::new_record_id() {
        Ok(id) => id,
        Err(_) => {
            let outcome = Outcome::NotAsked {
                reason: NotAskedReason::NoRecordId,
            };
            return (
                PrTriageAdvisor {
                    enabled: true,
                    status: "not_asked".to_string(),
                    reason: Some(NotAskedReason::NoRecordId.as_str().to_string()),
                    advisory_label: None,
                    stack_conflict_label: None,
                    reviewer_route_label: None,
                    backend: None,
                    latency_ms: None,
                },
                outcome,
                None,
                None,
            );
        }
    };

    let line = match request::pr_triage_request(context, &record_id) {
        Ok(line) => line,
        Err(reason) => {
            let outcome = Outcome::NotAsked { reason };
            return (
                PrTriageAdvisor {
                    enabled: true,
                    status: "not_asked".to_string(),
                    reason: Some(reason.as_str().to_string()),
                    advisory_label: None,
                    stack_conflict_label: None,
                    reviewer_route_label: None,
                    backend: None,
                    latency_ms: None,
                },
                outcome,
                None,
                Some(record_id),
            );
        }
    };

    let started = Instant::now();
    let outcome = match socket {
        Some(path) => client::ask(path, &line, deadline),
        None => Outcome::Unavailable {
            reason: UnavailableReason::SocketNotFound,
        },
    };
    let latency_ms = outcome
        .asked()
        .then(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));

    let advisor = advisor_from_outcome(&outcome, latency_ms);
    (advisor, outcome, latency_ms, Some(record_id))
}

fn admit_slot(outcome: &Outcome, slot: &str, allowed: &[&str]) -> Option<String> {
    outcome
        .chosen(slot)
        .and_then(|chosen| allowed.iter().copied().find(|known| *known == chosen))
        .map(str::to_string)
}

fn advisor_from_outcome(outcome: &Outcome, latency_ms: Option<u64>) -> PrTriageAdvisor {
    match outcome {
        Outcome::ModelAnswered { backend, .. } => {
            let advisory_label = admit_slot(
                outcome,
                request::PR_TRIAGE_SLOT,
                request::PR_TRIAGE_PRIORITIES,
            );
            let stack_conflict_label = admit_slot(
                outcome,
                request::PR_TRIAGE_STACK_CONFLICT_SLOT,
                request::PR_TRIAGE_STACK_CONFLICTS,
            );
            let reviewer_route_label = admit_slot(
                outcome,
                request::PR_TRIAGE_REVIEWER_ROUTE_SLOT,
                request::PR_TRIAGE_REVIEWER_ROUTES,
            );
            let status = if advisory_label.is_some() {
                "answered"
            } else {
                "abstained"
            };
            PrTriageAdvisor {
                enabled: true,
                status: status.to_string(),
                reason: None,
                advisory_label,
                stack_conflict_label,
                reviewer_route_label,
                backend: Some(backend.clone()),
                latency_ms,
            }
        }
        Outcome::ModelAbstained { backend, .. } => PrTriageAdvisor {
            enabled: true,
            status: "abstained".to_string(),
            reason: None,
            advisory_label: None,
            stack_conflict_label: None,
            reviewer_route_label: None,
            backend: Some(backend.clone()),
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

fn resolve_local_ref(repo: &Path, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let candidates = [
        trimmed.to_string(),
        format!("refs/remotes/origin/{trimmed}"),
    ];
    for candidate in candidates {
        if let Ok(resolved) = git_text(repo, &["rev-parse", "--verify", "--quiet", &candidate]) {
            let oid = resolved.trim();
            if !oid.is_empty() {
                return Some(oid.to_string());
            }
        }
    }
    None
}

fn resolve_local_commit_oid(repo: &Path, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let spec = format!("{trimmed}^{{commit}}");
    git_text(repo, &["rev-parse", "--verify", "--quiet", &spec])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|oid| !oid.is_empty())
}

fn resolve_local_pr_head(
    repo: &Path,
    pr_number: Option<u64>,
    head_oid: Option<&str>,
    head_ref: Option<&str>,
) -> Option<String> {
    if let Some(oid) = head_oid.and_then(|raw| resolve_local_commit_oid(repo, raw)) {
        return Some(oid);
    }
    if let Some(number) = pr_number.filter(|&n| n > 0) {
        let canonical = format!("refs/waylode/pr/{number}/head");
        if let Some(oid) = resolve_local_ref(repo, &canonical) {
            return Some(oid);
        }
        let legacy = format!("refs/remotes/pr/{number}");
        if let Some(oid) = resolve_local_ref(repo, &legacy) {
            return Some(oid);
        }
    }
    head_ref.and_then(|raw| resolve_local_ref(repo, raw))
}

fn resolve_local_base(repo: &Path, base_ref: Option<&str>, has_pr_hint: bool) -> Option<String> {
    if let Some(base) = base_ref {
        return resolve_local_ref(repo, base);
    }
    if has_pr_hint {
        for candidate in ["refs/remotes/origin/HEAD", "main", "master", "HEAD"] {
            if let Some(oid) = resolve_local_ref(repo, candidate) {
                return Some(oid);
            }
        }
    }
    None
}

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
    let head_oid_hint = req
        .head_oid
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let has_pr_hint = req.pr_number.is_some_and(|n| n > 0) || head_oid_hint.is_some();

    let resolved_base = resolve_local_base(repo, base_ref, has_pr_hint);
    let resolved_head = resolve_local_pr_head(repo, req.pr_number, head_oid_hint, head_ref);

    // 1. Prefer deterministic local branch/ref comparison when both refs exist locally.
    if let (Some(base_oid), Some(head_oid)) = (resolved_base.as_deref(), resolved_head.as_deref()) {
        if let Ok(compare) = GitReader::get_compare_files(repo_path, base_oid, head_oid) {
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
            return Ok((
                PrTriageDiffScope {
                    source: "branch_diff".to_string(),
                    base_ref: base_ref.map(str::to_string),
                    head_ref: head_ref.map(str::to_string),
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
    if base_ref.is_none() && head_ref.is_none() && !has_pr_hint {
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
                resolve_local_ref(repo, "HEAD"),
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
        scan_error: (!risk.error.is_empty()).then_some(risk.error.clone()),
        overlapping_pr_files,
        repo_overlapping_files: risk.overlapping_files,
        worktrees_involved: risk.worktrees_involved,
        scanned_worktrees: risk.scanned_worktrees,
        truncated,
        items: matched,
    }
}

fn local_diff_paths(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    cache: &mut BTreeMap<(String, String), BTreeSet<String>>,
) -> BTreeSet<String> {
    let key = (base_oid.to_string(), head_oid.to_string());
    if let Some(existing) = cache.get(&key) {
        return existing.clone();
    }
    let range = format!("{base_oid}...{head_oid}");
    let paths = git_text(repo, &["diff", "--name-only", &range])
        .ok()
        .map(|raw| {
            raw.lines()
                .map(normalize_rel_path)
                .filter(|p| !p.is_empty())
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    cache.insert(key, paths.clone());
    paths
}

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
        scanned_prs = scanned_prs.saturating_add(1);
        let peer_paths = local_diff_paths(repo, base_oid, other_oid, peer_diff_cache);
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
                "Local refs and diff paths are unavailable; fetch this pull request or inspect its Files tab to assess risk locally."
                    .to_string(),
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
