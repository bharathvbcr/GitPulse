// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repo-scoped pull request coordination service.
//!
//! Owns three concerns shared across desktop UI commands and MCP tools:
//!
//! 1. **Preflight policy evaluation ([`PrGatePolicy`])**: fail-closed defaults
//!    blocking PR creation and merges on stale `head_oid`, merge conflicts,
//!    failing CI checks, and failed `ci_local` notes, with optional per-repo
//!    overrides and explicit caller override justification recording.
//! 2. **Head-OID-keyed PR ordering cache**: caches full [`PrOrderReport`]
//!    snapshots keyed by canonical repository path, base OIDs, open PR
//!    `(number, head_oid)` signatures, and DevMap `code_graph.json` mtime, plus
//!    incremental pairwise merge-tree verdicts and per-PR changed file lists.
//! 3. **Bounded GitHub Actions job log cache**: fetches and parses failed job
//!    logs (`##[group]` / `##[error]` markers), keyed by `(check_run_id, head_oid)`
//!    with strict per-log (128 KiB) and per-repo (10 MiB) LRU budgets.

use super::pr_order::{
    order_local_refs_with_coordinator, order_repo_snapshot_with_coordinator,
    order_snapshot_entries_with_coordinator, ListedPrs, PrConflictPair, PrOrderReport,
    PrSnapshotEntry, PrSnapshotOptions,
};
use super::pr_preflight::{
    preflight_against, preflight_pull_request, BaseSource, PrPreflightReport,
};
use super::{
    bounded_error, capture_gh_api_text, discover_github_remote, gh_api_error_message,
    gh_unavailable_reason, probe_gh_cli, sanitize_gh_body,
};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use crate::preflight_policy::{decide_gate, PreflightGateDecision, PreflightPolicyOutcome};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum total cached bytes (order snapshots + job logs) per repository.
pub const MAX_REPO_CACHE_BYTES: usize = 10 * 1024 * 1024;

/// Maximum raw tail bytes retained per GitHub Actions job log.
pub const MAX_JOB_LOG_BYTES: usize = 128 * 1024;

/// Maximum per-repo policy JSON size read from disk.
const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;

/// Maximum failed step summaries extracted from a single job log.
const MAX_FAILED_STEPS: usize = 20;

/// Maximum error lines retained per failed step.
const MAX_ERROR_LINES_PER_STEP: usize = 15;

/// Maximum structured steps retained from a single job log.
const MAX_LOG_STEPS: usize = 64;

/// Maximum lines retained per structured step.
const MAX_LINES_PER_STEP: usize = 200;

/// Maximum bytes retained for a single structured step line.
const MAX_STEP_LINE_BYTES: usize = 1024;

/// Maximum characters retained for an override reason.
const MAX_OVERRIDE_REASON_CHARS: usize = 512;

/// Cap on cached full order snapshots per repo.
const MAX_ORDER_SNAPSHOTS: usize = 16;

/// Cap on cached pairwise merge verdicts per repo.
const MAX_PAIR_CACHE_ENTRIES: usize = 1024;

/// Cap on cached per-PR changed-file lists per repo.
const MAX_PR_FILES_CACHE_ENTRIES: usize = 256;

/// Cap on in-memory override audit entries per repo.
const MAX_OVERRIDE_AUDIT_ENTRIES: usize = 100;

/// How a preflight blocker about unmet required checks begins.
pub(crate) const REQUIRED_CHECKS_UNMET: &str = "Required status check(s) not passing";

fn default_true() -> bool {
    true
}

/// Per-repository preflight gate policy governing PR creation and merges.
///
/// Defaults are strictly fail-closed so repositories without explicit
/// configuration enforce full preflight gating automatically.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGatePolicy {
    /// Block merge when remote PR `head_oid` differs from the reviewed `head_oid`.
    #[serde(default = "default_true")]
    pub block_on_stale_head: bool,
    /// Block create/merge when local quarantined `git merge-tree` or GitHub
    /// reports merge conflicts.
    #[serde(default = "default_true")]
    pub block_on_merge_conflict: bool,
    /// Block merge when any GitHub Check Run has failed.
    #[serde(default = "default_true")]
    pub block_on_failing_checks: bool,
    /// Block create/merge when a local `ci_local` verification note recorded a failure.
    #[serde(default = "default_true")]
    pub block_on_failed_ci_local: bool,
    /// Block merge when GitHub branch protection (`BLOCKED`/`BEHIND`), review
    /// decision (`REVIEW_REQUIRED`/`CHANGES_REQUESTED`), required approvals,
    /// CODEOWNERS, or unresolved review threads are not satisfied.
    #[serde(default = "default_true")]
    pub block_on_branch_protection: bool,
    /// Optional per-repo relaxation: allow draft PR creation in advisory mode.
    #[serde(default)]
    pub allow_draft_pr_bypass: bool,
    /// Optional per-repo relaxation: downgrade failed `ci_local` notes to advisory warnings.
    #[serde(default)]
    pub advisory_ci_local: bool,
    /// Lets a person turn GitHub auto-merge on for a pull request. Off unless
    /// the repository's policy file says otherwise: from then on GitHub
    /// decides when the merge happens.
    #[serde(default)]
    pub allow_auto_merge: bool,
}

impl Default for PrGatePolicy {
    fn default() -> Self {
        Self {
            block_on_stale_head: true,
            block_on_merge_conflict: true,
            block_on_failing_checks: true,
            block_on_failed_ci_local: true,
            block_on_branch_protection: true,
            allow_draft_pr_bypass: false,
            advisory_ci_local: false,
            allow_auto_merge: false,
        }
    }
}

/// Which PR mutation is being evaluated against [`PrGatePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrGateAction {
    Create {
        base_ref: String,
        is_draft: bool,
    },
    Merge {
        number: u64,
        expected_head_oid: String,
    },
    AutoMerge {
        number: u64,
        expected_head_oid: String,
    },
}

/// The pull request [`PrCoordinator::enforce_create_gate`] is asked about.
#[derive(Debug, Clone, Copy)]
pub struct PrCreateGate<'a> {
    /// The local branch it opens from; `None` is the checked-out branch.
    pub head_ref: Option<&'a str>,
    pub base_ref: &'a str,
    pub base_source: BaseSource<'a>,
    pub is_draft: bool,
    pub override_preflight: bool,
    pub override_reason: Option<&'a str>,
}

/// Result of evaluating a preflight report against [`PrGatePolicy`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateEvaluation {
    pub decision: PreflightGateDecision,
    pub allowed: bool,
    pub overridden: bool,
    pub override_reason: Option<String>,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
    pub policy: PrGatePolicy,
    pub policy_outcome: PreflightPolicyOutcome,
}

/// Recorded audit entry when a caller explicitly overrides a blocked preflight gate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateOverrideRecord {
    pub timestamp_unix: u64,
    pub action: String,
    pub target: String,
    pub head_oid: String,
    pub blockers: Vec<String>,
    pub reason: Option<String>,
}

/// One failed step extracted from a GitHub Actions job log (`##[group]` / `##[error]`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailedCheckStep {
    pub name: String,
    pub error_lines: Vec<String>,
}

/// One step of a job log: its `##[group]` heading and everything printed until
/// the next step starts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckLogStep {
    pub name: String,
    pub has_error: bool,
    pub lines: Vec<String>,
    /// Lines were left out; the last ones and the errors are kept.
    #[serde(default)]
    pub truncated: bool,
}

/// Bounded diagnostic log report for a GitHub Actions Check Run / job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunLogsReport {
    pub available: bool,
    pub check_run_id: u64,
    pub head_oid: String,
    pub cached: bool,
    pub failed_steps: Vec<FailedCheckStep>,
    #[serde(default)]
    pub steps: Vec<CheckLogStep>,
    /// Steps left out of `steps` because the log had more than are kept.
    #[serde(default)]
    pub steps_omitted: usize,
    pub log_tail: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub error: Option<String>,
}

impl CheckRunLogsReport {
    pub fn unavailable(
        check_run_id: u64,
        head_oid: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            available: false,
            check_run_id,
            head_oid: head_oid.into(),
            cached: false,
            failed_steps: Vec::new(),
            steps: Vec::new(),
            steps_omitted: 0,
            log_tail: String::new(),
            truncated: false,
            total_bytes: 0,
            error: Some(bounded_error(error.into())),
        }
    }
}

/// Loads optional per-repo [`PrGatePolicy`] from `.gitpulse/pr-gate-policy.json`
/// or `.waylode/pr-gate-policy.json`. Falls back to fail-closed defaults when
/// absent, oversized, or unparseable.
pub fn load_repo_gate_policy(repo: &Path) -> PrGatePolicy {
    for rel in [
        ".gitpulse/pr-gate-policy.json",
        ".waylode/pr-gate-policy.json",
    ] {
        let path = repo.join(rel);
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_POLICY_FILE_BYTES {
            continue;
        }
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(policy) = serde_json::from_slice::<PrGatePolicy>(&bytes) {
                return policy;
            }
        }
    }
    PrGatePolicy::default()
}

fn sanitize_override_reason(reason: Option<&str>) -> Option<String> {
    let raw = reason?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned = sanitize_gh_body(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_OVERRIDE_REASON_CHARS {
        Some(trimmed.to_string())
    } else {
        Some(trimmed.chars().take(MAX_OVERRIDE_REASON_CHARS).collect())
    }
}

/// Evaluates `report` against `policy` for `action`.
///
/// Returns `Err` when any policy-enforced blocker is active and
/// `override_preflight` is `false`.
pub fn evaluate_preflight_gate(
    report: &PrPreflightReport,
    policy: &PrGatePolicy,
    action: &PrGateAction,
    override_preflight: bool,
    override_reason: Option<&str>,
) -> Result<PrGateEvaluation, CommandError> {
    let mut blockers: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = report.warnings.clone();
    let mut downgraded_to_advisory = false;

    // 1. Empty or stale head_oid check (merge and auto-merge).
    if let PrGateAction::Merge {
        number,
        expected_head_oid,
    }
    | PrGateAction::AutoMerge {
        number,
        expected_head_oid,
    } = action
    {
        let op = match action {
            PrGateAction::AutoMerge { .. } => "auto-merge",
            _ => "merge",
        };
        // A preflight that could not read the pull request (gh missing or
        // signed out) has no head to compare with the pin and no mergeability
        // to judge. That is a check that did not run, so it refuses rather
        // than reporting what a check that ran and passed reports. No policy
        // setting relaxes it; like every blocker, only an explicit, recorded
        // `override_preflight` admits the merge.
        if report.head_oid.trim().is_empty() {
            let why = report
                .mergeability
                .reason
                .as_deref()
                .or(report.warnings.first().map(String::as_str))
                .unwrap_or("no reason given");
            blockers.push(format!(
                "preflight could not read the head commit of PR #{number} ({why}), so the {op} cannot be checked"
            ));
        }
        if expected_head_oid.trim().is_empty() {
            blockers.push(format!(
                "{op} for PR #{number} names no reviewed head commit to pin"
            ));
        }
        if policy.block_on_stale_head
            && !report.head_oid.trim().is_empty()
            && !expected_head_oid.trim().is_empty()
            && report.head_oid != *expected_head_oid
        {
            blockers.push(format!(
                "head commit for PR #{number} is stale (expected {}, found {})",
                &expected_head_oid[..8.min(expected_head_oid.len())],
                &report.head_oid[..8.min(report.head_oid.len())]
            ));
        }
    }

    // 2. Mergeability check (conflict OR any non-clean state such as "unknown").
    let forge_conflict = report
        .blockers
        .iter()
        .find(|b| b.contains("reports merge conflicts on this"));
    if report.mergeability.state == "conflict" || forge_conflict.is_some() {
        let msg = if report.mergeability.state == "conflict" {
            let preview = report
                .mergeability
                .conflict_paths
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            if preview.is_empty() {
                format!(
                    "local merge-tree detected {} conflict(s) against {}",
                    report.mergeability.conflict_paths_total, report.base_ref
                )
            } else {
                format!(
                    "local merge-tree detected {} conflict(s) against {} ({preview})",
                    report.mergeability.conflict_paths_total, report.base_ref
                )
            }
        } else {
            forge_conflict.cloned().unwrap_or_default()
        };
        if policy.block_on_merge_conflict {
            blockers.push(msg);
        } else {
            downgraded_to_advisory = true;
            warnings.push(format!("Advisory conflict: {msg}"));
        }
    } else if report.mergeability.state != "clean" {
        let detail = report
            .mergeability
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        let msg = format!(
            "mergeability state is '{}' against {}{detail}",
            report.mergeability.state, report.base_ref
        );
        if matches!(
            action,
            PrGateAction::Merge { .. } | PrGateAction::AutoMerge { .. }
        ) || policy.block_on_merge_conflict
        {
            blockers.push(msg);
        } else {
            downgraded_to_advisory = true;
            warnings.push(format!("Advisory mergeability: {msg}"));
        }
    }

    // 3. Failing GitHub CI checks.
    if !report.failing_checks.is_empty() {
        let names = report
            .failing_checks
            .iter()
            .take(5)
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let msg = format!(
            "{} CI check run(s) failed: {names}",
            report.failing_checks.len()
        );
        if policy.block_on_failing_checks {
            blockers.push(msg);
        } else {
            downgraded_to_advisory = true;
            warnings.push(format!("Advisory CI failure: {msg}"));
        }
    }

    // 4. Local `ci_local` verification note.
    if report.ci_note.status == "failed" {
        let msg = "local ci_local verification note recorded a failure".to_string();
        if policy.block_on_failed_ci_local && !policy.advisory_ci_local {
            blockers.push(msg);
        } else {
            downgraded_to_advisory = true;
            warnings.push(format!("Advisory ci_local: {msg}"));
        }
    }

    // 4b. Branch protection, review decision, CODEOWNERS, and unresolved review threads (merge and auto-merge).
    if matches!(
        action,
        PrGateAction::Merge { .. } | PrGateAction::AutoMerge { .. }
    ) {
        let is_auto_merge = matches!(action, PrGateAction::AutoMerge { .. });
        let mut bp_issues: Vec<String> = Vec::new();
        let mut waiting_issues: Vec<String> = Vec::new();
        match report.merge_state.trim().to_ascii_uppercase().as_str() {
            "BLOCKED" => {
                waiting_issues.push("merge requirements are not met (merge state: BLOCKED)".into());
            }
            "BEHIND" => {
                waiting_issues.push(
                    "pull request branch is behind its base branch (merge state: BEHIND)".into(),
                );
            }
            _ => {}
        }
        match report.review_decision.trim().to_ascii_uppercase().as_str() {
            "REVIEW_REQUIRED" => {
                waiting_issues.push(
                    "required approving review is missing (review decision: REVIEW_REQUIRED)"
                        .into(),
                );
            }
            "CHANGES_REQUESTED" => {
                bp_issues
                    .push("reviewer requested changes (review decision: CHANGES_REQUESTED)".into());
            }
            _ => {}
        }
        if let Some(ref bp) = report.branch_protection {
            if let Some(required) = bp.approvals_missing(&report.review_decision) {
                waiting_issues.push(format!(
                    "branch protection requires {required} approving review(s) ({} approved)",
                    bp.approving_review_count
                ));
            }
            if bp.requires_code_owner_reviews == Some(true)
                && bp.code_owner_approval_satisfied != Some(true)
            {
                waiting_issues.push("CODEOWNERS review approval is required before merging".into());
            }
            if bp.unresolved_threads_block() {
                let plus = if bp.unresolved_threads_truncated {
                    "+"
                } else {
                    ""
                };
                waiting_issues.push(format!(
                    "{}{plus} unresolved review thread(s) must be resolved before merging",
                    bp.unresolved_thread_count
                ));
            }
        }
        // Only the preflight knew every check, so its finding is taken over.
        waiting_issues.extend(
            report
                .blockers
                .iter()
                .filter(|b| b.contains(REQUIRED_CHECKS_UNMET))
                .cloned(),
        );
        // GitHub is known to wait in these states only. In any other, or while
        // it has not worked one out, `gh pr merge --auto` may merge on the spot,
        // and what this gate would only wait on blocks.
        let github_waits = matches!(
            report.merge_state.trim().to_ascii_uppercase().as_str(),
            "BLOCKED" | "BEHIND"
        );
        if is_auto_merge && github_waits {
            for msg in waiting_issues {
                downgraded_to_advisory = true;
                warnings.push(format!("Advisory auto-merge wait: {msg}"));
            }
        } else {
            bp_issues.extend(waiting_issues);
        }
        for msg in bp_issues {
            if policy.block_on_branch_protection {
                blockers.push(msg);
            } else {
                downgraded_to_advisory = true;
                warnings.push(format!("Advisory branch protection: {msg}"));
            }
        }
    }

    // 5. Structural blockers (detached HEAD, head == base, PR not OPEN, draft merge).
    let mut structural_blockers = Vec::new();
    for b in &report.blockers {
        let already_classified = b.contains("check run(s) failed")
            || b.contains("ci_local verification note")
            || b.contains("conflicting path")
            || b.contains("reports merge conflicts on this")
            || b.contains("merge state: BLOCKED")
            || b.contains("merge state: BEHIND")
            || b.contains("review decision: REVIEW_REQUIRED")
            || b.contains("review decision: CHANGES_REQUESTED")
            || b.contains("approving review(s)")
            || b.contains("CODEOWNERS review approval")
            || b.contains("unresolved review thread(s)")
            || b.contains(REQUIRED_CHECKS_UNMET);
        if !already_classified {
            structural_blockers.push(b.clone());
        }
    }

    // Optional per-repo draft PR bypass moves policy blockers to warnings,
    // while preserving structural blockers (e.g. detached HEAD or head == base).
    if let PrGateAction::Create { is_draft: true, .. } = action {
        if policy.allow_draft_pr_bypass && !blockers.is_empty() {
            downgraded_to_advisory = true;
            for b in blockers.drain(..) {
                warnings.push(format!("Draft PR advisory: {b}"));
            }
        }
    }

    blockers.extend(structural_blockers);

    // 6. Fail-closed catch-all on the overall verdict. Only `ready` and `warn`
    // pass on their own; `blocked` passes only when this policy itself made
    // what blocked it advisory; `unknown` and any verdict this build does not
    // know refuse.
    if blockers.is_empty() {
        match report.verdict.as_str() {
            "ready" | "warn" => {}
            "blocked" if downgraded_to_advisory => {}
            "blocked" => {
                blockers.push("preflight verdict is 'blocked'; refusing fail-closed".to_string())
            }
            other => blockers.push(format!(
                "preflight verdict is '{other}' (must be 'ready' or 'warn'); refusing fail-closed"
            )),
        }
    }

    let clean_reason = sanitize_override_reason(override_reason);
    let action_desc = match action {
        PrGateAction::Create { base_ref, .. } => format!("PR creation into {base_ref}"),
        PrGateAction::Merge { number, .. } => format!("merge for PR #{number}"),
        PrGateAction::AutoMerge { number, .. } => format!("auto-merge for PR #{number}"),
    };
    let refusal_code = if !matches!(report.verdict.as_str(), "ready" | "warn" | "blocked")
        || report.mergeability.state != "clean" && report.mergeability.state != "conflict"
    {
        "preflight_unknown"
    } else {
        "preflight_blocked"
    };
    let refusal_reason = if blockers.is_empty() {
        String::new()
    } else {
        format!(
            "Preflight gate refused {action_desc}: {}. Resolve blockers or pass override_preflight=true.",
            blockers.join("; ")
        )
    };

    let policy_outcome = decide_gate(
        blockers.clone(),
        warnings.clone(),
        true,
        override_preflight,
        clean_reason.clone(),
        refusal_code,
        refusal_reason.clone(),
        "Resolve blockers or pass override_preflight=true.",
    );

    if policy_outcome.allowed {
        return Ok(PrGateEvaluation {
            decision: policy_outcome.decision,
            allowed: true,
            overridden: policy_outcome.overridden,
            override_reason: policy_outcome.override_reason.clone(),
            blockers,
            warnings,
            policy: policy.clone(),
            policy_outcome,
        });
    }

    Err(CommandError::plain(refusal_reason))
}

// ---------------------------------------------------------------------------
// Bounded LRU cache types for PR ordering and Actions job logs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedOrderSnapshot {
    report: PrOrderReport,
    last_used: u64,
    size_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPairEntry {
    pair: PrConflictPair,
    last_used: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPrFilesEntry {
    files: Vec<String>,
    last_used: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedLogEntry {
    report: CheckRunLogsReport,
    last_used: u64,
    size_bytes: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedOrderCache {
    clock: u64,
    snapshots: HashMap<String, CachedOrderSnapshot>,
    pairs: HashMap<String, CachedPairEntry>,
    pr_files: HashMap<String, CachedPrFilesEntry>,
}

#[derive(Debug, Default)]
struct CoordinatorState {
    clock: u64,
    snapshots: HashMap<String, CachedOrderSnapshot>,
    pairs: HashMap<String, CachedPairEntry>,
    pr_files: HashMap<String, CachedPrFilesEntry>,
    logs: HashMap<String, CachedLogEntry>,
    override_audit: Vec<PrGateOverrideRecord>,
}

impl CoordinatorState {
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }

    fn total_bytes(&self) -> usize {
        let snap_bytes: usize = self.snapshots.values().map(|s| s.size_bytes).sum();
        let log_bytes: usize = self.logs.values().map(|l| l.size_bytes).sum();
        let pair_bytes = self.pairs.len().saturating_mul(160);
        let file_bytes: usize = self
            .pr_files
            .values()
            .map(|e| e.files.iter().map(String::len).sum::<usize>() + 64)
            .sum();
        snap_bytes
            .saturating_add(log_bytes)
            .saturating_add(pair_bytes)
            .saturating_add(file_bytes)
    }

    fn evict_lru(&mut self, max_bytes: usize) -> Vec<String> {
        let mut evicted_log_keys = Vec::new();

        while self.snapshots.len() > MAX_ORDER_SNAPSHOTS {
            if let Some(oldest) = self
                .snapshots
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                self.snapshots.remove(&oldest);
            } else {
                break;
            }
        }

        while self.pairs.len() > MAX_PAIR_CACHE_ENTRIES {
            if let Some(oldest) = self
                .pairs
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                self.pairs.remove(&oldest);
            } else {
                break;
            }
        }

        while self.pr_files.len() > MAX_PR_FILES_CACHE_ENTRIES {
            if let Some(oldest) = self
                .pr_files
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                self.pr_files.remove(&oldest);
            } else {
                break;
            }
        }

        while self.total_bytes() > max_bytes {
            let oldest_log = self
                .logs
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, v)| (k.clone(), v.last_used));
            let oldest_snap = self
                .snapshots
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, v)| (k.clone(), v.last_used));

            match (oldest_log, oldest_snap) {
                (Some((lk, lt)), Some((sk, st))) => {
                    if lt <= st {
                        self.logs.remove(&lk);
                        evicted_log_keys.push(lk);
                    } else {
                        self.snapshots.remove(&sk);
                    }
                }
                (Some((lk, _)), None) => {
                    self.logs.remove(&lk);
                    evicted_log_keys.push(lk);
                }
                (None, Some((sk, _))) => {
                    self.snapshots.remove(&sk);
                }
                (None, None) => {
                    // Fall back to evicting oldest pair/file entries if still over budget.
                    if let Some(oldest) = self
                        .pairs
                        .iter()
                        .min_by_key(|(_, v)| v.last_used)
                        .map(|(k, _)| k.clone())
                    {
                        self.pairs.remove(&oldest);
                    } else if let Some(oldest) = self
                        .pr_files
                        .iter()
                        .min_by_key(|(_, v)| v.last_used)
                        .map(|(k, _)| k.clone())
                    {
                        self.pr_files.remove(&oldest);
                    } else {
                        break;
                    }
                }
            }
        }

        evicted_log_keys
    }
}

/// Repo-scoped PR coordination service managing preflight gating, cached PR
/// ordering, and bounded Actions job log indexing.
pub struct PrCoordinator {
    repo_root: PathBuf,
    cache_dir: PathBuf,
    max_cache_bytes: usize,
    state: Mutex<CoordinatorState>,
}

fn repo_cache_hash(repo_root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(repo_root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    waylode_protocol::canonical::hex_encode(&digest)[..16].to_string()
}

fn default_cache_dir_for_repo(repo_root: &Path) -> PathBuf {
    let base = crate::path_layout::runtime_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("waylode-runtime"));
    base.join("pr-coordinator").join(repo_cache_hash(repo_root))
}

fn canonicalize_repo_key(repo_path: &str) -> PathBuf {
    let p = PathBuf::from(repo_path);
    fs::canonicalize(&p).unwrap_or(p)
}

fn coordinator_registry() -> &'static Mutex<HashMap<PathBuf, Arc<PrCoordinator>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<PrCoordinator>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Applies the repository's agent-output review gate to a pull request merge.
///
/// `gh pr merge` lands the pull request's head on the remote with no local
/// `git merge` for [`crate::harness::review::gate`] to read, so the merge gate
/// asks with the head branch its preflight read. A refusal is recorded in the
/// ledger like any other gate decision. No preflight override reaches this.
fn enforce_merge_review_gate(
    repo_path: &str,
    number: u64,
    head_ref: &str,
    head_oid: &str,
) -> Result<(), CommandError> {
    let number = number.to_string();
    let argv = ["gh", "pr", "merge", number.as_str()];
    let target = crate::harness::render_command(&argv);
    crate::harness::review::gate_pr_head(repo_path, &target, head_ref, head_oid)
        .map_err(|refused| crate::harness::record_review_refusal(repo_path, &argv, &refused).into())
}

impl PrCoordinator {
    /// Returns the shared repo-scoped coordinator for `repo_path`.
    pub fn for_repo(repo_path: &str) -> Arc<Self> {
        let key = canonicalize_repo_key(repo_path);
        let mut guard = coordinator_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&key) {
            return Arc::clone(existing);
        }
        let cache_dir = default_cache_dir_for_repo(&key);
        let coord = Arc::new(Self::with_cache_dir(
            key.clone(),
            cache_dir,
            MAX_REPO_CACHE_BYTES,
        ));
        guard.insert(key, Arc::clone(&coord));
        coord
    }

    /// Creates an isolated coordinator backed by `cache_dir` with `max_cache_bytes`.
    pub fn with_cache_dir(repo_root: PathBuf, cache_dir: PathBuf, max_cache_bytes: usize) -> Self {
        let mut state = CoordinatorState::default();
        // Best-effort hydration from persisted order cache on disk.
        let order_cache_path = cache_dir.join("order-cache.json");
        if let Ok(bytes) = fs::read(&order_cache_path) {
            if bytes.len() <= max_cache_bytes {
                if let Ok(persisted) = serde_json::from_slice::<PersistedOrderCache>(&bytes) {
                    state.clock = persisted.clock;
                    state.snapshots = persisted.snapshots;
                    state.pairs = persisted.pairs;
                    state.pr_files = persisted.pr_files;
                }
            }
        }
        Self {
            repo_root,
            cache_dir,
            max_cache_bytes,
            state: Mutex::new(state),
        }
    }

    /// Loads this repository's [`PrGatePolicy`] (fail-closed by default).
    pub fn gate_policy(&self) -> PrGatePolicy {
        load_repo_gate_policy(&self.repo_root)
    }

    /// Runs fresh local preflight of the branch `create` opens from against
    /// [`PrGatePolicy`], and records nothing: what is asked before a push.
    pub fn check_create_gate(
        &self,
        repo_path: &str,
        create: &PrCreateGate<'_>,
    ) -> Result<(PrPreflightReport, PrGateEvaluation), CommandError> {
        let report = preflight_against(
            repo_path,
            None,
            Some(create.base_ref),
            create.base_source,
            create.head_ref,
        )?;
        let policy = self.gate_policy();
        let action = PrGateAction::Create {
            base_ref: create.base_ref.to_string(),
            is_draft: create.is_draft,
        };
        let eval = evaluate_preflight_gate(
            &report,
            &policy,
            &action,
            create.override_preflight,
            create.override_reason,
        )?;
        Ok((report, eval))
    }

    /// [`Self::check_create_gate`] just before `gh pr create`, with an override
    /// written to the audit record.
    pub fn enforce_create_gate(
        &self,
        repo_path: &str,
        create: &PrCreateGate<'_>,
    ) -> Result<(PrPreflightReport, PrGateEvaluation), CommandError> {
        let (report, eval) = self.check_create_gate(repo_path, create)?;
        if eval.overridden {
            self.record_override(
                "create",
                create.base_ref,
                &report.head_oid,
                &eval.blockers,
                eval.override_reason.as_deref(),
            );
        }
        Ok((report, eval))
    }

    /// Runs fresh preflight (never serving stale verdicts) and enforces
    /// [`PrGatePolicy`] before `gh pr merge`.
    pub fn enforce_merge_gate(
        &self,
        repo_path: &str,
        number: u64,
        expected_head_oid: &str,
        override_preflight: bool,
        override_reason: Option<&str>,
    ) -> Result<(PrPreflightReport, PrGateEvaluation), CommandError> {
        let report = preflight_pull_request(repo_path, Some(number), None)?;
        let policy = self.gate_policy();
        let action = PrGateAction::Merge {
            number,
            expected_head_oid: expected_head_oid.to_string(),
        };
        let eval = evaluate_preflight_gate(
            &report,
            &policy,
            &action,
            override_preflight,
            override_reason,
        )?;
        // After the preflight verdict and outside it: `override_preflight`
        // admits a blocked preflight, never an unreviewed agent attempt.
        let landing_oid = if expected_head_oid.trim().is_empty() {
            report.head_oid.as_str()
        } else {
            expected_head_oid
        };
        enforce_merge_review_gate(repo_path, number, &report.head_ref, landing_oid)?;
        if eval.overridden {
            self.record_override(
                "merge",
                &format!("#{number}"),
                &report.head_oid,
                &eval.blockers,
                eval.override_reason.as_deref(),
            );
        }
        Ok((report, eval))
    }

    /// Evaluates [`PrGateAction::AutoMerge`] against [`PrGatePolicy`] before
    /// `gh pr merge --auto`, where the repository's policy allows auto-merge.
    /// Waiting states (branch protection, pending reviews/checks) are advisory
    /// where GitHub reports that it waits for them (`BLOCKED`, `BEHIND`),
    /// while hard blockers (draft, conflicts, failing checks, stale head,
    /// requested changes) and the merge review gate are still enforced.
    pub fn enforce_auto_merge_gate(
        &self,
        repo_path: &str,
        number: u64,
        expected_head_oid: &str,
        override_preflight: bool,
        override_reason: Option<&str>,
    ) -> Result<(PrPreflightReport, PrGateEvaluation), CommandError> {
        let policy = self.gate_policy();
        if !policy.allow_auto_merge {
            return Err(
                "Auto-merge is off for this repository, so nothing was sent. Set \"allow_auto_merge\": true in .gitpulse/pr-gate-policy.json to allow it."
                    .into(),
            );
        }
        let report = preflight_pull_request(repo_path, Some(number), None)?;
        let action = PrGateAction::AutoMerge {
            number,
            expected_head_oid: expected_head_oid.to_string(),
        };
        let eval = evaluate_preflight_gate(
            &report,
            &policy,
            &action,
            override_preflight,
            override_reason,
        )?;
        // After the preflight verdict and outside it: `override_preflight`
        // admits a blocked preflight, never an unreviewed agent attempt.
        let landing_oid = if expected_head_oid.trim().is_empty() {
            report.head_oid.as_str()
        } else {
            expected_head_oid
        };
        enforce_merge_review_gate(repo_path, number, &report.head_ref, landing_oid)?;
        if eval.overridden {
            self.record_override(
                "auto_merge",
                &format!("#{number}"),
                &report.head_oid,
                &eval.blockers,
                eval.override_reason.as_deref(),
            );
        }
        Ok((report, eval))
    }

    /// Returns recorded override justifications for this repository.
    pub fn override_audit_records(&self) -> Vec<PrGateOverrideRecord> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .override_audit
            .clone()
    }

    fn record_override(
        &self,
        action: &str,
        target: &str,
        head_oid: &str,
        blockers: &[String],
        reason: Option<&str>,
    ) {
        let timestamp_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let record = PrGateOverrideRecord {
            timestamp_unix,
            action: action.to_string(),
            target: target.to_string(),
            head_oid: head_oid.to_string(),
            blockers: blockers.to_vec(),
            reason: reason.map(str::to_string),
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.override_audit.push(record.clone());
            if st.override_audit.len() > MAX_OVERRIDE_AUDIT_ENTRIES {
                let excess = st.override_audit.len() - MAX_OVERRIDE_AUDIT_ENTRIES;
                st.override_audit.drain(0..excess);
            }
        }
        // Best-effort append to runtime audit log.
        if fs::create_dir_all(&self.cache_dir).is_ok() {
            if let Ok(line) = serde_json::to_string(&record) {
                let audit_path = self.cache_dir.join("override-audit.jsonl");
                if let Ok(mut file) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(audit_path)
                {
                    use std::io::Write as _;
                    let _ = writeln!(file, "{line}");
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Unified Repo-Level PR Ordering Snapshot API & Cache
    // -----------------------------------------------------------------------

    /// Computes or serves from cache a repo-level [`PrOrderReport`] snapshot,
    /// using live GitHub PR metadata when `gh` is available and falling back
    /// cleanly to local `refs/waylode/pr/*` refs when offline or unauthenticated.
    pub fn order_snapshot(
        &self,
        repo_path: &str,
        pr_numbers: Option<&[u64]>,
        options: PrSnapshotOptions,
    ) -> Result<PrOrderReport, CommandError> {
        order_repo_snapshot_with_coordinator(repo_path, pr_numbers, options, self)
    }

    /// Computes or serves from cache a repo-level [`PrOrderReport`] snapshot
    /// strictly from locally synced `refs/waylode/pr/*` (and legacy
    /// `refs/remotes/pr/*`) refs with zero `gh` CLI or network calls.
    pub fn order_snapshot_from_local_refs(
        &self,
        repo_path: &str,
        base_ref: Option<&str>,
        pr_numbers: Option<&[u64]>,
        options: PrSnapshotOptions,
    ) -> Result<PrOrderReport, CommandError> {
        order_local_refs_with_coordinator(repo_path, base_ref, pr_numbers, options, self)
    }

    /// Computes or serves from cache a repo-level [`PrOrderReport`] snapshot
    /// from caller-supplied [`PrSnapshotEntry`] records (either live GitHub
    /// metadata or locally discovered PR refs), without network ref fetches.
    pub fn order_snapshot_from_entries(
        &self,
        repo: &Path,
        entries: Vec<PrSnapshotEntry>,
        options: PrSnapshotOptions,
    ) -> PrOrderReport {
        let prs_total = entries.len();
        let prs_truncated = prs_total > options.max_prs;
        order_snapshot_entries_with_coordinator(
            repo,
            "origin",
            entries,
            ListedPrs {
                total: prs_total,
                truncated: prs_truncated,
            },
            options,
            self,
            |_staging, _rname, num| {
                Err(format!(
                    "local commit for PR #{num} is missing in offline snapshot"
                ))
            },
        )
    }

    pub(crate) fn get_order_snapshot(&self, key: &str) -> Option<PrOrderReport> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.snapshots.contains_key(key) {
            return None;
        }
        let now = st.tick();
        let entry = st.snapshots.get_mut(key)?;
        entry.last_used = now;
        let mut report = entry.report.clone();
        report.from_cache = true;
        Some(report)
    }

    pub(crate) fn put_order_snapshot(&self, key: String, report: &PrOrderReport) {
        let size_bytes = serde_json::to_vec(report).map(|v| v.len()).unwrap_or(1024);
        if size_bytes > self.max_cache_bytes {
            return;
        }
        let persisted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.tick();
            let mut stored = report.clone();
            stored.from_cache = false;
            st.snapshots.insert(
                key,
                CachedOrderSnapshot {
                    report: stored,
                    last_used: now,
                    size_bytes,
                },
            );
            let evicted_logs = st.evict_lru(self.max_cache_bytes);
            for lk in evicted_logs {
                let _ = fs::remove_file(self.log_file_path(&lk));
            }
            PersistedOrderCache {
                clock: st.clock,
                snapshots: st.snapshots.clone(),
                pairs: st.pairs.clone(),
                pr_files: st.pr_files.clone(),
            }
        };
        self.persist_order_cache(&persisted);
    }

    pub(crate) fn pair_cache_key(pr_a: u64, head_a: &str, pr_b: u64, head_b: &str) -> String {
        if (pr_a, head_a) <= (pr_b, head_b) {
            format!("{pr_a}:{head_a}|{pr_b}:{head_b}")
        } else {
            format!("{pr_b}:{head_b}|{pr_a}:{head_a}")
        }
    }

    pub(crate) fn get_cached_pair(
        &self,
        pr_a: u64,
        head_a: &str,
        pr_b: u64,
        head_b: &str,
    ) -> Option<PrConflictPair> {
        let key = Self::pair_cache_key(pr_a, head_a, pr_b, head_b);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.pairs.contains_key(&key) {
            return None;
        }
        let now = st.tick();
        let entry = st.pairs.get_mut(&key)?;
        entry.last_used = now;
        let mut pair = entry.pair.clone();
        // Ensure returned pr_a / pr_b match caller's ordering.
        pair.pr_a = pr_a;
        pair.pr_b = pr_b;
        Some(pair)
    }

    pub(crate) fn put_cached_pair(
        &self,
        pr_a: u64,
        head_a: &str,
        pr_b: u64,
        head_b: &str,
        pair: &PrConflictPair,
    ) {
        // Only cache deterministic clean or conflict verdicts.
        if pair.state != "clean" && pair.state != "conflict" {
            return;
        }
        let key = Self::pair_cache_key(pr_a, head_a, pr_b, head_b);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = st.tick();
        st.pairs.insert(
            key,
            CachedPairEntry {
                pair: pair.clone(),
                last_used: now,
            },
        );
        let evicted_logs = st.evict_lru(self.max_cache_bytes);
        drop(st);
        for lk in evicted_logs {
            let _ = fs::remove_file(self.log_file_path(&lk));
        }
    }

    pub(crate) fn get_cached_pr_files(
        &self,
        pr_number: u64,
        head_oid: &str,
        base_oid: &str,
    ) -> Option<Vec<String>> {
        if head_oid.is_empty() || base_oid.is_empty() {
            return None;
        }
        let key = format!("{pr_number}:{head_oid}:{base_oid}");
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.pr_files.contains_key(&key) {
            return None;
        }
        let now = st.tick();
        let entry = st.pr_files.get_mut(&key)?;
        entry.last_used = now;
        Some(entry.files.clone())
    }

    pub(crate) fn put_cached_pr_files(
        &self,
        pr_number: u64,
        head_oid: &str,
        base_oid: &str,
        files: &[String],
    ) {
        if head_oid.is_empty() || base_oid.is_empty() {
            return;
        }
        let key = format!("{pr_number}:{head_oid}:{base_oid}");
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = st.tick();
        st.pr_files.insert(
            key,
            CachedPrFilesEntry {
                files: files.to_vec(),
                last_used: now,
            },
        );
        let evicted_logs = st.evict_lru(self.max_cache_bytes);
        drop(st);
        for lk in evicted_logs {
            let _ = fs::remove_file(self.log_file_path(&lk));
        }
    }

    fn persist_order_cache(&self, persisted: &PersistedOrderCache) {
        if fs::create_dir_all(&self.cache_dir).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(persisted) else {
            return;
        };
        if bytes.len() > self.max_cache_bytes {
            return;
        }
        let target = self.cache_dir.join("order-cache.json");
        let tmp = self
            .cache_dir
            .join(format!("order-cache.{}.tmp", std::process::id()));
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &target);
        }
    }

    // -----------------------------------------------------------------------
    // Bounded Actions Job Log Cache
    // -----------------------------------------------------------------------

    fn log_cache_key(check_run_id: u64, head_oid: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(head_oid.as_bytes());
        let head_hash = waylode_protocol::canonical::hex_encode(&hasher.finalize());
        format!("{check_run_id}-{}", &head_hash[..16])
    }

    fn log_file_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join("logs").join(format!("{key}.json"))
    }

    /// Reads a cached [`CheckRunLogsReport`] for `(check_run_id, head_oid)`
    /// from memory or local runtime disk storage.
    pub fn get_cached_check_run_logs(
        &self,
        check_run_id: u64,
        head_oid: &str,
    ) -> Option<CheckRunLogsReport> {
        if check_run_id == 0 {
            return None;
        }
        let key = Self::log_cache_key(check_run_id, head_oid);
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.logs.contains_key(&key) {
                let now = st.tick();
                if let Some(entry) = st.logs.get_mut(&key) {
                    entry.last_used = now;
                    let mut report = entry.report.clone();
                    report.cached = true;
                    return Some(report);
                }
            }
        }
        // Check persisted disk cache (shared across desktop UI and MCP processes).
        let path = self.log_file_path(&key);
        let bytes = fs::read(&path).ok()?;
        if bytes.len() > MAX_JOB_LOG_BYTES * 2 {
            return None;
        }
        let mut report: CheckRunLogsReport = serde_json::from_slice(&bytes).ok()?;
        if !report.available {
            return None;
        }
        report.cached = true;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.tick();
            st.logs.insert(
                key,
                CachedLogEntry {
                    report: report.clone(),
                    last_used: now,
                    size_bytes: bytes.len(),
                },
            );
            let evicted = st.evict_lru(self.max_cache_bytes);
            drop(st);
            for lk in evicted {
                let _ = fs::remove_file(self.log_file_path(&lk));
            }
        }
        Some(report)
    }

    /// Stores a fetched [`CheckRunLogsReport`] into memory and bounded local runtime storage.
    pub fn put_cached_check_run_logs(&self, report: &CheckRunLogsReport) {
        if !report.available || report.check_run_id == 0 {
            return;
        }
        let key = Self::log_cache_key(report.check_run_id, &report.head_oid);
        let mut to_store = report.clone();
        to_store.cached = false;
        let Ok(bytes) = serde_json::to_vec(&to_store) else {
            return;
        };
        if bytes.len() > self.max_cache_bytes {
            return;
        }
        let evicted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = st.tick();
            st.logs.insert(
                key.clone(),
                CachedLogEntry {
                    report: to_store,
                    last_used: now,
                    size_bytes: bytes.len(),
                },
            );
            st.evict_lru(self.max_cache_bytes)
        };
        for lk in evicted {
            let _ = fs::remove_file(self.log_file_path(&lk));
        }
        let logs_dir = self.cache_dir.join("logs");
        if fs::create_dir_all(&logs_dir).is_ok() {
            let target = self.log_file_path(&key);
            let tmp = logs_dir.join(format!("{key}.{}.tmp", std::process::id()));
            if fs::write(&tmp, &bytes).is_ok() {
                let _ = fs::rename(&tmp, &target);
            }
        }
    }

    /// Fetches or serves from cache the bounded Actions job log for `(check_run_id, head_oid)`.
    ///
    /// When `is_actions_job` is `false`, returns an explicit unavailable report
    /// without invoking `gh api` so non-Actions external check runs never emit
    /// HTTP 404 requests to `/actions/jobs/{id}/logs`.
    pub fn fetch_check_run_logs(
        &self,
        repo_path: &str,
        check_run_id: u64,
        head_oid: &str,
        is_actions_job: bool,
    ) -> CheckRunLogsReport {
        if !is_actions_job {
            return CheckRunLogsReport::unavailable(
                check_run_id,
                head_oid,
                "Job logs are only available for GitHub Actions jobs. Open Details to view external CI logs.",
            );
        }
        if check_run_id == 0 {
            return CheckRunLogsReport::unavailable(
                0,
                head_oid,
                "Check lacks a GitHub Actions job ID for log retrieval",
            );
        }
        if let Some(cached) = self.get_cached_check_run_logs(check_run_id, head_oid) {
            return cached;
        }
        if let Err(err) = validate_repo(repo_path) {
            return CheckRunLogsReport::unavailable(check_run_id, head_oid, err.into_message());
        }
        if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
            return CheckRunLogsReport::unavailable(check_run_id, head_oid, reason);
        }
        let remote = match discover_github_remote(repo_path) {
            Ok(Some(r)) => r,
            Ok(None) => {
                return CheckRunLogsReport::unavailable(
                    check_run_id,
                    head_oid,
                    "No GitHub remote configured",
                )
            }
            Err(err) => {
                return CheckRunLogsReport::unavailable(check_run_id, head_oid, err.into_message())
            }
        };
        let endpoint = format!(
            "repos/{}/{}/actions/jobs/{check_run_id}/logs",
            remote.owner, remote.name
        );
        let output = match capture_gh_api_text(&remote, &endpoint, Duration::from_secs(30)) {
            Ok(out) => out,
            Err(err) => {
                return CheckRunLogsReport::unavailable(check_run_id, head_oid, err.into_message())
            }
        };
        if !output.success {
            return CheckRunLogsReport::unavailable(
                check_run_id,
                head_oid,
                gh_api_error_message(&output),
            );
        }
        let report = parse_actions_job_log(check_run_id, head_oid, &output.stdout);
        self.put_cached_check_run_logs(&report);
        report
    }

    /// Test helper returning current cached byte count.
    #[cfg(test)]
    pub(crate) fn cached_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_bytes()
    }
}

/// Convenience entry point for Tauri commands and MCP tools.
pub fn fetch_check_run_logs_cached(
    repo_path: &str,
    check_run_id: u64,
    head_oid: &str,
    is_actions_job: bool,
) -> CheckRunLogsReport {
    PrCoordinator::for_repo(repo_path).fetch_check_run_logs(
        repo_path,
        check_run_id,
        head_oid,
        is_actions_job,
    )
}

// ---------------------------------------------------------------------------
// GitHub Actions job log parser
// ---------------------------------------------------------------------------

/// Strips ANSI CSI escape sequences (e.g. `\x1b[31m`) from a log line.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips optional leading GitHub Actions RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SS.nnnnnnnZ `).
fn strip_actions_timestamp(line: &str) -> &str {
    let bytes = line.as_bytes();
    if bytes.len() > 21
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
    {
        if let Some(space_idx) = line.find(' ') {
            if space_idx <= 36 && line[..space_idx].ends_with('Z') {
                return &line[space_idx + 1..];
            }
        }
    }
    line
}

fn is_error_signal_line(line: &str) -> bool {
    line.starts_with("##[error]")
        || line.contains("Process completed with exit code ")
            && !line.contains("Process completed with exit code 0")
        || line.starts_with("Error: ")
        || line.starts_with("error[E")
        || line.starts_with("error:")
        || line.starts_with("FAIL ")
        || line.contains("panicked at ")
}

fn truncate_step_line(line: &str) -> String {
    if line.len() <= MAX_STEP_LINE_BYTES {
        return line.to_string();
    }
    let mut end = MAX_STEP_LINE_BYTES;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// The runner's own line before the cleanup of the actions a job used. It is
/// the one step heading that is not a group.
const POST_JOB_HEADING: &str = "Post job cleanup.";

/// Steps read from a job log, bounded in number and in lines per step.
#[derive(Default)]
struct LogSteps {
    kept: Vec<CheckLogStep>,
    omitted: usize,
    /// The current step is one the runner started, so a group is part of it.
    in_run_step: bool,
}

impl LogSteps {
    fn start(&mut self, name: String, in_run_step: bool) {
        if self.kept.len() == MAX_LOG_STEPS {
            // A step that failed is what the reader came for.
            let oldest = self.kept.iter().position(|s| !s.has_error).unwrap_or(0);
            self.kept.remove(oldest);
            self.omitted += 1;
        }
        self.kept.push(CheckLogStep {
            name,
            has_error: false,
            lines: Vec::new(),
            truncated: false,
        });
        self.in_run_step = in_run_step;
    }

    /// Adds a printed line to the current step. A long step keeps its end and
    /// its errors: a failure is printed last.
    fn push(&mut self, line: &str, is_error: bool) {
        let Some(step) = self.kept.last_mut() else {
            return;
        };
        step.has_error |= is_error;
        if line.trim().is_empty() {
            return;
        }
        if step.lines.len() == MAX_LINES_PER_STEP {
            let oldest = step
                .lines
                .iter()
                .position(|l| !is_error_signal_line(l.trim()))
                .unwrap_or(0);
            step.lines.remove(oldest);
            step.truncated = true;
        }
        step.lines.push(truncate_step_line(line));
    }
}

/// Parses a raw GitHub Actions job log into its steps, the errors of each, and
/// a tail of at most [`MAX_JOB_LOG_BYTES`] bytes.
///
/// The runner prints `##[group]Run …` with a step's command and inputs, then
/// `##[endgroup]`, and only then what the step printed. A step therefore lasts
/// until the next one starts, not until its group ends, and a group that an
/// action opens in between (`Fetching the repository`) belongs to that step.
pub fn parse_actions_job_log(
    check_run_id: u64,
    head_oid: &str,
    raw_bytes: &[u8],
) -> CheckRunLogsReport {
    let total_bytes = raw_bytes.len();
    let truncated = total_bytes > MAX_JOB_LOG_BYTES;

    let text = String::from_utf8_lossy(raw_bytes);
    let mut steps = LogSteps::default();
    let mut failed_steps: Vec<FailedCheckStep> = Vec::new();
    // Where the current step's errors go once it has one. Steps can share a name.
    let mut failed_step: Option<usize> = None;

    for raw_line in text.lines() {
        let stripped_ansi = strip_ansi(raw_line);
        let line = strip_actions_timestamp(stripped_ansi.trim_end_matches('\r'));
        let trimmed = line.trim();

        if let Some(group_name) = trimmed.strip_prefix("##[group]") {
            let name = sanitize_gh_body(group_name.trim());
            let runs = name.starts_with("Run ");
            if steps.in_run_step && !runs {
                steps.push(&name, false);
            } else if !name.is_empty() {
                steps.start(name, runs);
                failed_step = None;
            }
            continue;
        }
        if trimmed.starts_with("##[endgroup]") {
            continue;
        }
        if trimmed == POST_JOB_HEADING {
            steps.start(POST_JOB_HEADING.trim_end_matches('.').to_string(), true);
            failed_step = None;
            continue;
        }

        let is_err = is_error_signal_line(trimmed);
        steps.push(&sanitize_gh_body(line), is_err);
        if !is_err {
            continue;
        }
        let error = sanitize_gh_body(trimmed.strip_prefix("##[error]").unwrap_or(trimmed).trim());
        if error.is_empty() {
            continue;
        }
        match failed_step {
            Some(idx) => {
                let lines = &mut failed_steps[idx].error_lines;
                if lines.len() < MAX_ERROR_LINES_PER_STEP && !lines.contains(&error) {
                    lines.push(error);
                }
            }
            None if failed_steps.len() < MAX_FAILED_STEPS => {
                failed_step = Some(failed_steps.len());
                failed_steps.push(FailedCheckStep {
                    name: steps
                        .kept
                        .last()
                        .map_or_else(|| "Job output".to_string(), |step| step.name.clone()),
                    error_lines: vec![error],
                });
            }
            None => {}
        }
    }

    // Build bounded raw tail from the end of the log (up to MAX_JOB_LOG_BYTES).
    let tail_slice = if truncated {
        let start = total_bytes.saturating_sub(MAX_JOB_LOG_BYTES);
        let slice = &raw_bytes[start..];
        // Align to next newline when slicing mid-line.
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            &slice[pos + 1..]
        } else {
            slice
        }
    } else {
        raw_bytes
    };
    let tail_text = String::from_utf8_lossy(tail_slice);
    let log_tail = sanitize_gh_body(&strip_ansi(&tail_text));

    CheckRunLogsReport {
        available: true,
        check_run_id,
        head_oid: head_oid.to_string(),
        cached: false,
        failed_steps,
        steps: steps.kept,
        steps_omitted: steps.omitted,
        log_tail,
        truncated,
        total_bytes,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::pr_preflight::{
        PrPreflightCiNote, PrPreflightCollisionRadar, PrPreflightDevmapBlast,
        PrPreflightMergeability,
    };
    use crate::github::PullRequestCheckRun;

    fn sample_preflight() -> PrPreflightReport {
        PrPreflightReport {
            verdict: "ready".into(),
            number: Some(42),
            head_ref: "feat/demo".into(),
            base_ref: "main".into(),
            head_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            base_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            working_tree_clean: true,
            dirty_files_count: 0,
            ci_note: PrPreflightCiNote {
                status: "passed".into(),
                verdict: Some("pass".into()),
                checked_by: Some("ci_local".into()),
                verified_at: Some(1_700_000_000),
                reason: None,
            },
            mergeability: PrPreflightMergeability {
                state: "clean".into(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: None,
            },
            collision_radar: PrPreflightCollisionRadar {
                state: "clean".into(),
                odb_conflicts: 0,
                claim_conflicts: 0,
                semantic_conflicts: 0,
                conflict_paths: Vec::new(),
                truncated: false,
                reason: None,
            },
            devmap_blast: PrPreflightDevmapBlast {
                available: false,
                changed_files_count: 0,
                total_impacted: 0,
                affected_tests_count: 0,
                truncated: false,
                reason: None,
            },
            ci_status: "success".into(),
            failing_checks: Vec::new(),
            pending_checks: Vec::new(),
            merge_state: "CLEAN".into(),
            review_decision: "APPROVED".into(),
            branch_protection: None,
            auto_merge_allowed: false,
            merge_gate_passes: false,
            auto_merge_gate_passes: false,
            warnings: Vec::new(),
            blockers: Vec::new(),
        }
    }

    #[test]
    fn default_gate_policy_blocks_branch_protection_review_decision_and_unresolved_threads() {
        let policy = PrGatePolicy::default();
        let mut report = sample_preflight();
        report.merge_state = "BLOCKED".into();
        report.review_decision = "REVIEW_REQUIRED".into();
        report.branch_protection = Some(crate::github::PrBranchProtectionSummary {
            available: true,
            required_checks: Vec::new(),
            required_approving_review_count: Some(1),
            approving_review_count: 0,
            requires_code_owner_reviews: Some(true),
            code_owner_approval_satisfied: Some(false),
            requires_conversation_resolution: Some(true),
            unresolved_thread_count: 1,
            unresolved_threads_truncated: false,
            fallback_notice: None,
        });
        let action = PrGateAction::Merge {
            number: 42,
            expected_head_oid: report.head_oid.clone(),
        };

        let err = evaluate_preflight_gate(&report, &policy, &action, false, None).unwrap_err();
        let msg = err.into_message();
        assert!(msg.contains("BLOCKED"), "expected BLOCKED blocker: {msg}");
        assert!(
            msg.contains("REVIEW_REQUIRED"),
            "expected REVIEW_REQUIRED blocker: {msg}"
        );
        assert!(
            msg.contains("CODEOWNERS"),
            "expected CODEOWNERS blocker: {msg}"
        );
        assert!(
            msg.contains("1 unresolved review thread"),
            "expected unresolved thread blocker: {msg}"
        );

        let eval =
            evaluate_preflight_gate(&report, &policy, &action, true, Some("Maintainer override"))
                .unwrap();
        assert!(eval.allowed);
        assert!(eval.overridden);
        assert_eq!(eval.override_reason.as_deref(), Some("Maintainer override"));
    }

    /// Counted approvals decide; where the reviews could not be read, GitHub's
    /// own decision does. The preflight goes by the same rule.
    #[test]
    fn unread_reviews_go_by_the_review_decision() {
        let policy = PrGatePolicy::default();
        let action = PrGateAction::Merge {
            number: 42,
            expected_head_oid: sample_preflight().head_oid,
        };
        let mut report = sample_preflight();
        for (available, allowed) in [(false, true), (true, false)] {
            report.branch_protection = Some(crate::github::PrBranchProtectionSummary {
                available,
                required_approving_review_count: Some(1),
                ..Default::default()
            });
            assert_eq!(
                evaluate_preflight_gate(&report, &policy, &action, false, None)
                    .is_ok_and(|gate| gate.allowed),
                allowed,
                "available: {available}"
            );
        }
    }

    /// An open bot comment on an unprotected repository does not hold a merge
    /// back, and the policy switch covers required checks like the rest.
    #[test]
    fn branch_protection_blocks_only_what_the_repository_requires() {
        let action = PrGateAction::Merge {
            number: 42,
            expected_head_oid: sample_preflight().head_oid,
        };
        let mut report = sample_preflight();
        report.branch_protection = Some(crate::github::PrBranchProtectionSummary {
            available: true,
            unresolved_thread_count: 1,
            ..Default::default()
        });
        let strict = PrGatePolicy::default();
        assert!(
            evaluate_preflight_gate(&report, &strict, &action, false, None)
                .unwrap()
                .allowed
        );

        report.verdict = "blocked".into();
        report
            .blockers
            .push(format!("{REQUIRED_CHECKS_UNMET}: lint"));
        assert!(evaluate_preflight_gate(&report, &strict, &action, false, None).is_err());
        let advisory = PrGatePolicy {
            block_on_branch_protection: false,
            ..PrGatePolicy::default()
        };
        assert!(
            evaluate_preflight_gate(&report, &advisory, &action, false, None)
                .unwrap()
                .allowed
        );
    }

    /// A GitLab merge request passes the merge gate only when GitLab says that it
    /// can be merged; a status this build does not know blocks too.
    #[test]
    fn merge_gate_refuses_every_gitlab_status_but_mergeable() {
        let judge = |status: &str| {
            let facts = crate::github::forge::gitlab::gitlab_merge_facts(false, status);
            let mut report = sample_preflight();
            report.merge_state = facts.merge_state.into();
            report.review_decision = facts.review_decision.into();
            crate::github::pr_preflight::report_branch_protection(
                facts.merge_state,
                facts.review_decision,
                &[],
                None,
                &mut report.blockers,
                &mut report.warnings,
            );
            if !report.blockers.is_empty() {
                report.verdict = "blocked".into();
            }
            let action = PrGateAction::Merge {
                number: 42,
                expected_head_oid: report.head_oid.clone(),
            };
            evaluate_preflight_gate(&report, &PrGatePolicy::default(), &action, false, None)
                .map_err(CommandError::into_message)
        };
        assert!(judge("mergeable").expect("mergeable").allowed);
        for (status, says) in [
            ("not_approved", "REVIEW_REQUIRED"),
            ("requested_changes", "CHANGES_REQUESTED"),
            ("need_rebase", "BEHIND"),
            ("conflict", "merge conflicts"),
            ("discussions_not_resolved", "BLOCKED"),
            ("ci_must_pass", "BLOCKED"),
            ("ci_still_running", "BLOCKED"),
            ("checking", "BLOCKED"),
            ("unchecked", "BLOCKED"),
            ("preparing", "BLOCKED"),
            ("a_status_added_later", "BLOCKED"),
            ("", "BLOCKED"),
        ] {
            let refused = judge(status).expect_err(status);
            assert!(refused.contains(says), "{status:?}: {refused}");
        }
    }

    #[test]
    fn auto_merge_gate_downgrades_waiting_states_and_keeps_hard_blockers() {
        let policy = PrGatePolicy::default();
        let mut waiting = sample_preflight();
        waiting.verdict = "blocked".into();
        waiting.merge_state = "BLOCKED".into();
        waiting.review_decision = "REVIEW_REQUIRED".into();
        waiting.branch_protection = Some(crate::github::PrBranchProtectionSummary {
            available: true,
            required_checks: vec!["CI / test".into()],
            required_approving_review_count: Some(2),
            approving_review_count: 1,
            requires_code_owner_reviews: Some(true),
            code_owner_approval_satisfied: Some(false),
            requires_conversation_resolution: Some(true),
            unresolved_thread_count: 2,
            unresolved_threads_truncated: false,
            fallback_notice: None,
        });
        waiting.blockers = vec![
            "Merge requirements are not met (merge state: BLOCKED)".into(),
            "Required approving review is missing (review decision: REVIEW_REQUIRED)".into(),
            "Branch protection requires 2 approving review(s) (1 approved)".into(),
            "CODEOWNERS review approval is required before merging".into(),
            format!("{REQUIRED_CHECKS_UNMET}: CI / test"),
            "2 unresolved review thread(s) must be resolved before merging".into(),
        ];

        // Immediate Merge still refuses waiting states.
        let merge_action = PrGateAction::Merge {
            number: 42,
            expected_head_oid: waiting.head_oid.clone(),
        };
        assert!(evaluate_preflight_gate(&waiting, &policy, &merge_action, false, None).is_err());

        // AutoMerge downgrades waiting states to advisory warnings and allows without override.
        let auto_action = PrGateAction::AutoMerge {
            number: 42,
            expected_head_oid: waiting.head_oid.clone(),
        };
        let eval = evaluate_preflight_gate(&waiting, &policy, &auto_action, false, None)
            .expect("auto-merge should allow waiting states without override");
        assert!(eval.allowed);
        assert!(!eval.overridden);
        assert!(eval.blockers.is_empty(), "{:?}", eval.blockers);
        assert!(
            eval.warnings.iter().any(|w| w.contains("BLOCKED")),
            "{:?}",
            eval.warnings
        );
        assert!(
            eval.warnings.iter().any(|w| w.contains("REVIEW_REQUIRED")),
            "{:?}",
            eval.warnings
        );
        assert!(
            eval.warnings.iter().any(|w| w.contains("CODEOWNERS")),
            "{:?}",
            eval.warnings
        );
        assert!(
            eval.warnings
                .iter()
                .any(|w| w.contains(REQUIRED_CHECKS_UNMET)),
            "{:?}",
            eval.warnings
        );

        // BEHIND alone is also downgraded for AutoMerge.
        let mut behind = sample_preflight();
        behind.verdict = "blocked".into();
        behind.merge_state = "BEHIND".into();
        behind.blockers =
            vec!["Pull request branch is behind its base branch (merge state: BEHIND)".into()];
        let eval = evaluate_preflight_gate(&behind, &policy, &auto_action, false, None)
            .expect("auto-merge should allow BEHIND without override");
        assert!(eval.allowed);
        assert!(eval.warnings.iter().any(|w| w.contains("BEHIND")));

        // In a state that gh merges on the spot, there is no wait: it refuses.
        // One that says nothing may turn out to be such a state by then.
        for merge_state in ["CLEAN", "HAS_HOOKS", "UNSTABLE", "UNKNOWN", "", "NEW_STATE"] {
            let mut at_once = waiting.clone();
            at_once.merge_state = merge_state.into();
            assert!(
                evaluate_preflight_gate(&at_once, &policy, &auto_action, false, None).is_err(),
                "{merge_state:?}"
            );
        }

        // Hard blockers still refuse AutoMerge:
        // 1. Stale head
        let stale_action = PrGateAction::AutoMerge {
            number: 42,
            expected_head_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
        };
        let err = evaluate_preflight_gate(&waiting, &policy, &stale_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("stale"), "{err}");

        // 2. Empty expected_head_oid
        let unpinned_action = PrGateAction::AutoMerge {
            number: 42,
            expected_head_oid: String::new(),
        };
        assert!(evaluate_preflight_gate(&waiting, &policy, &unpinned_action, false, None).is_err());

        // 3. CHANGES_REQUESTED
        let mut changes_req = waiting.clone();
        changes_req.review_decision = "CHANGES_REQUESTED".into();
        let err = evaluate_preflight_gate(&changes_req, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("CHANGES_REQUESTED"), "{err}");

        // 4. Failing CI check (even when REQUIRED_CHECKS_UNMET is downgraded)
        let mut failing_ci = waiting.clone();
        failing_ci.failing_checks.push(PullRequestCheckRun {
            name: "CI / test".into(),
            status: "COMPLETED".into(),
            conclusion: "FAILURE".into(),
            check_run_id: Some(1),
            workflow_run_id: Some(1),
            is_actions_job: true,
            details_url: String::new(),
            workflow_name: "CI".into(),
            bucket: "fail".into(),
        });
        let err = evaluate_preflight_gate(&failing_ci, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("CI / test"), "{err}");

        // 5. Failed local ci_local note
        let mut failed_local = waiting.clone();
        failed_local.ci_note.status = "failed".into();
        let err = evaluate_preflight_gate(&failed_local, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("ci_local"), "{err}");

        // 6. Merge conflict
        let mut conflict = waiting.clone();
        conflict.mergeability.state = "conflict".into();
        conflict.mergeability.conflict_paths = vec!["src/lib.rs".into()];
        conflict.mergeability.conflict_paths_total = 1;
        let err = evaluate_preflight_gate(&conflict, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("conflict"), "{err}");

        // 7. Non-clean mergeability ("unknown")
        let mut unknown_merge = waiting.clone();
        unknown_merge.mergeability.state = "unknown".into();
        assert!(
            evaluate_preflight_gate(&unknown_merge, &policy, &auto_action, false, None).is_err()
        );

        // 8. Draft PR (structural blocker)
        let mut draft = waiting.clone();
        draft
            .blockers
            .push("Pull request is still marked as draft".into());
        let err = evaluate_preflight_gate(&draft, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("draft"), "{err}");

        // 9. Non-open PR (structural blocker)
        let mut closed = waiting.clone();
        closed.blockers.push("Pull request state is CLOSED".into());
        let err = evaluate_preflight_gate(&closed, &policy, &auto_action, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("CLOSED"), "{err}");
    }

    #[test]
    fn default_gate_policy_blocks_stale_head_conflicts_failing_ci_and_failed_ci_local() {
        let policy = PrGatePolicy::default();
        let action = PrGateAction::Merge {
            number: 42,
            expected_head_oid: "cccccccccccccccccccccccccccccccccccccccc".into(),
        };
        let mut report = sample_preflight();
        report.mergeability.state = "conflict".into();
        report.mergeability.conflict_paths = vec!["src/lib.rs".into()];
        report.mergeability.conflict_paths_total = 1;
        report.ci_note.status = "failed".into();
        report.failing_checks.push(PullRequestCheckRun {
            name: "cargo test".into(),
            status: "COMPLETED".into(),
            conclusion: "FAILURE".into(),
            check_run_id: Some(9001),
            workflow_run_id: Some(1),
            is_actions_job: true,
            details_url: "https://github.com/o/r/actions/runs/1/job/9001".into(),
            workflow_name: "CI".into(),
            bucket: "fail".into(),
        });

        let err = evaluate_preflight_gate(&report, &policy, &action, false, None).unwrap_err();
        let msg = err.into_message();
        assert!(msg.contains("stale"), "expected stale head blocker: {msg}");
        assert!(msg.contains("conflict"), "expected conflict blocker: {msg}");
        assert!(
            msg.contains("cargo test"),
            "expected failing CI blocker: {msg}"
        );
        assert!(
            msg.contains("ci_local"),
            "expected failed ci_local blocker: {msg}"
        );

        // Explicit override succeeds and records reason.
        let eval = evaluate_preflight_gate(
            &report,
            &policy,
            &action,
            true,
            Some("Emergency hotfix approved by maintainer"),
        )
        .unwrap();
        assert!(eval.allowed);
        assert!(eval.overridden);
        assert_eq!(
            eval.override_reason.as_deref(),
            Some("Emergency hotfix approved by maintainer")
        );
        assert_eq!(eval.blockers.len(), 4);
    }

    #[test]
    fn per_repo_policy_supports_draft_bypass_and_advisory_ci_local() {
        let policy = PrGatePolicy {
            allow_draft_pr_bypass: true,
            advisory_ci_local: true,
            ..PrGatePolicy::default()
        };

        let mut report = sample_preflight();
        report.number = None;
        report.ci_note.status = "failed".into();
        report.mergeability.state = "conflict".into();
        report.mergeability.conflict_paths = vec!["README.md".into()];
        report.mergeability.conflict_paths_total = 1;

        let draft_create = PrGateAction::Create {
            base_ref: "main".into(),
            is_draft: true,
        };
        let eval = evaluate_preflight_gate(&report, &policy, &draft_create, false, None).unwrap();
        assert!(eval.allowed);
        assert!(!eval.overridden);
        assert!(eval.blockers.is_empty());
        assert!(!eval.warnings.is_empty());

        // Non-draft PR still blocks on merge conflict, while ci_local stays advisory.
        let ready_create = PrGateAction::Create {
            base_ref: "main".into(),
            is_draft: false,
        };
        let err =
            evaluate_preflight_gate(&report, &policy, &ready_create, false, None).unwrap_err();
        let msg = err.into_message();
        assert!(msg.contains("conflict"));
        assert!(!msg.contains("ci_local"));
    }

    /// The report `preflight_pull_request` returns when `gh` is missing or
    /// signed out: nothing about the pull request could be read, so there is
    /// no head to compare with the pin and no mergeability to judge.
    fn preflight_that_could_not_run(reason: &str) -> PrPreflightReport {
        let mut report = sample_preflight();
        report.verdict = "unknown".into();
        report.head_ref = String::new();
        report.head_oid = String::new();
        report.base_oid = String::new();
        report.mergeability.state = "unknown".into();
        report.mergeability.reason = Some(reason.into());
        report.ci_note.status = "unknown".into();
        report.ci_status = "unknown".into();
        report.warnings = vec![reason.into()];
        report
    }

    #[test]
    fn a_merge_gate_that_could_not_run_refuses_instead_of_passing() {
        let policy = PrGatePolicy::default();
        let merge = PrGateAction::Merge {
            number: 42,
            expected_head_oid: "a".repeat(40),
        };
        let report = preflight_that_could_not_run("gh is not installed");
        let err = evaluate_preflight_gate(&report, &policy, &merge, false, None)
            .expect_err("a preflight that read nothing must not admit a merge");
        let msg = err.into_message();
        assert!(msg.contains("#42"), "{msg}");
        assert!(msg.contains("gh is not installed"), "{msg}");

        // The stale-head rule being switched off does not make an unread head
        // acceptable: that rule compares two heads, and here there is only one.
        let relaxed = PrGatePolicy {
            block_on_stale_head: false,
            ..PrGatePolicy::default()
        };
        assert!(evaluate_preflight_gate(&report, &relaxed, &merge, false, None).is_err());

        // A merge that names no reviewed head has nothing to pin either.
        let unpinned = PrGateAction::Merge {
            number: 42,
            expected_head_oid: String::new(),
        };
        assert!(
            evaluate_preflight_gate(&sample_preflight(), &policy, &unpinned, false, None).is_err()
        );

        // A report that did read the pull request still passes as before.
        let pinned = PrGateAction::Merge {
            number: 42,
            expected_head_oid: sample_preflight().head_oid,
        };
        assert!(
            evaluate_preflight_gate(&sample_preflight(), &policy, &pinned, false, None)
                .unwrap()
                .allowed
        );
    }

    /// The overall verdict is an allowlist: `ready` and `warn` pass, `blocked`
    /// passes only when this policy made its cause advisory, and `unknown`,
    /// an empty verdict or one this build does not know all refuse.
    #[test]
    fn gate_verdict_is_an_allowlist_with_only_the_policy_advisory_carve_out() {
        let policy = PrGatePolicy::default();
        let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let merge = PrGateAction::Merge {
            number: 42,
            expected_head_oid: head.into(),
        };

        assert!(
            evaluate_preflight_gate(&sample_preflight(), &policy, &merge, false, None)
                .unwrap()
                .allowed
        );
        let mut warn = sample_preflight();
        warn.verdict = "warn".into();
        warn.warnings.push("1 check run(s) still pending".into());
        assert!(evaluate_preflight_gate(&warn, &policy, &merge, false, None).is_ok());

        for bad in ["blocked", "unknown", "", "Ready", "mergeable"] {
            let mut report = sample_preflight();
            report.verdict = bad.into();
            let err = evaluate_preflight_gate(&report, &policy, &merge, false, None)
                .expect_err(bad)
                .into_message();
            assert!(err.contains(&format!("'{bad}'")), "{bad}: {err}");
        }

        let mut unknown_merge = sample_preflight();
        unknown_merge.mergeability.state = "unknown".into();
        unknown_merge.mergeability.reason = Some("merge-tree timed out after 10s budget".into());
        let err = evaluate_preflight_gate(&unknown_merge, &policy, &merge, false, None)
            .unwrap_err()
            .into_message();
        assert!(err.contains("'unknown'"), "{err}");
        assert!(err.contains("10s budget"), "{err}");

        let mut draft = sample_preflight();
        draft.verdict = "blocked".into();
        draft
            .blockers
            .push("Pull request is still marked as draft".into());
        assert!(evaluate_preflight_gate(&draft, &policy, &merge, false, None).is_err());

        // A failing check the policy makes advisory leaves the verdict
        // `blocked`; that, and only that, passes the catch-all.
        let mut failing = sample_preflight();
        failing.verdict = "blocked".into();
        failing
            .failing_checks
            .push(crate::github::PullRequestCheckRun {
                name: "clippy".into(),
                status: "COMPLETED".into(),
                conclusion: "FAILURE".into(),
                check_run_id: Some(12),
                workflow_run_id: None,
                is_actions_job: false,
                details_url: String::new(),
                workflow_name: "CI".into(),
                bucket: "fail".into(),
            });
        assert!(evaluate_preflight_gate(&failing, &policy, &merge, false, None).is_err());
        let advisory = PrGatePolicy {
            block_on_failing_checks: false,
            ..PrGatePolicy::default()
        };
        let eval = evaluate_preflight_gate(&failing, &advisory, &merge, false, None).unwrap();
        assert!(eval.allowed && !eval.overridden);
        assert!(eval
            .warnings
            .iter()
            .any(|w| w.starts_with("Advisory CI failure")));

        // An explicit, recorded override still admits a refused verdict.
        let mut unknown = sample_preflight();
        unknown.verdict = "unknown".into();
        let eval =
            evaluate_preflight_gate(&unknown, &policy, &merge, true, Some("verified by hand"))
                .unwrap();
        assert!(eval.allowed && eval.overridden);
    }

    #[test]
    fn parses_actions_group_markers_and_bounds_log_tail() {
        let sample = concat!(
            "2026-12-20T10:00:00.1234567Z ##[group]Run cargo test\n",
            "2026-12-20T10:00:01.0000000Z \x1b[31merror[E0425]: cannot find value `x`\x1b[0m\n",
            "2026-12-20T10:00:02.0000000Z ##[error]Process completed with exit code 101.\n",
            "2026-12-20T10:00:03.0000000Z ##[endgroup]\n",
            "2026-12-20T10:00:04.0000000Z ##[group]Post Checkout\n",
            "2026-12-20T10:00:05.0000000Z Cleaning up orphan processes\n",
            "2026-12-20T10:00:06.0000000Z ##[endgroup]\n"
        );
        let report = parse_actions_job_log(
            777,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            sample.as_bytes(),
        );
        assert!(report.available);
        assert!(!report.truncated);
        assert_eq!(report.failed_steps.len(), 1);
        assert_eq!(report.failed_steps[0].name, "Run cargo test");
        assert!(report.failed_steps[0]
            .error_lines
            .iter()
            .any(|l| l.contains("error[E0425]")));
        assert!(report.failed_steps[0]
            .error_lines
            .iter()
            .any(|l| l.contains("exit code 101")));
        assert!(!report.log_tail.contains("\x1b["));

        // Oversized log is bounded to MAX_JOB_LOG_BYTES and marked truncated.
        let huge = format!("{}##[error]tail failure\n", "a\n".repeat(MAX_JOB_LOG_BYTES));
        let bounded = parse_actions_job_log(
            778,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            huge.as_bytes(),
        );
        assert!(bounded.truncated);
        assert!(bounded.log_tail.len() <= MAX_JOB_LOG_BYTES);
        assert!(bounded.log_tail.contains("tail failure"));
    }

    #[test]
    fn fetch_check_run_logs_skips_gh_api_for_non_actions_check_runs() {
        let dir = tempfile::tempdir().unwrap();
        let coord =
            PrCoordinator::with_cache_dir(dir.path().to_path_buf(), dir.path().join("cache"), 4096);
        let report = coord.fetch_check_run_logs(
            "/nonexistent/path/must/not/be/inspected",
            9001,
            "head-sha",
            false,
        );
        assert!(!report.available);
        assert_eq!(report.check_run_id, 9001);
        assert!(report.steps.is_empty());
        assert!(report
            .error
            .as_deref()
            .unwrap_or("")
            .contains("GitHub Actions"));
    }

    /// The shape of a real failed job: a step's output, and so its error, comes
    /// after `##[endgroup]`, and an action opens groups of its own.
    #[test]
    fn a_step_holds_the_output_printed_after_its_group_ends() {
        let raw = concat!(
            "2026-12-28T21:55:17.3307380Z ##[group]Operating System\n",
            "2026-12-28T21:55:17.3313107Z Ubuntu\n",
            "2026-12-28T21:55:17.3315058Z ##[endgroup]\n",
            "2026-12-28T21:55:17.4315058Z Prepare all required actions\n",
            "2026-12-28T21:55:18.2061155Z ##[group]Run actions/checkout@v6\n",
            "2026-12-28T21:55:18.2061255Z with:\n",
            "2026-12-28T21:55:18.2072233Z ##[endgroup]\n",
            "2026-12-28T21:55:18.4645374Z ##[group]Fetching the repository\n",
            "2026-12-28T21:55:31.3182404Z * [new ref] main\n",
            "2026-12-28T21:55:31.3192404Z ##[endgroup]\n",
            "2026-12-28T21:55:34.0368438Z ##[group]Run set -euo pipefail\n",
            "2026-12-28T21:55:34.0368538Z bun run check\n",
            "2026-12-28T21:55:34.0413584Z ##[endgroup]\n",
            "2026-12-28T21:55:34.4413584Z checking 12 files\n",
            "2026-12-28T21:55:34.5068952Z ##[error]Process completed with exit code 1.\n",
            "2026-12-28T21:55:34.5189366Z Post job cleanup.\n",
            "2026-12-28T21:55:34.7156716Z Cleaning up orphan processes\n",
        );
        let report = parse_actions_job_log(77, "abc123", raw.as_bytes());
        let shape: Vec<(&str, bool, Vec<&str>)> = report
            .steps
            .iter()
            .map(|s| {
                let lines = s.lines.iter().map(|l| l.trim()).collect();
                (s.name.as_str(), s.has_error, lines)
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (
                    "Operating System",
                    false,
                    vec!["Ubuntu", "Prepare all required actions"]
                ),
                (
                    "Run actions/checkout@v6",
                    false,
                    vec!["with:", "Fetching the repository", "* [new ref] main"]
                ),
                (
                    "Run set -euo pipefail",
                    true,
                    vec![
                        "bun run check",
                        "checking 12 files",
                        "##[error]Process completed with exit code 1."
                    ]
                ),
                (
                    "Post job cleanup",
                    false,
                    vec!["Cleaning up orphan processes"]
                ),
            ]
        );
        assert_eq!(report.failed_steps.len(), 1);
        assert_eq!(report.failed_steps[0].name, "Run set -euo pipefail");
        assert_eq!(report.steps_omitted, 0);
    }

    #[test]
    fn a_long_log_keeps_the_end_of_a_step_and_the_steps_that_failed() {
        let mut raw = String::from("##[group]Run first\n##[endgroup]\n##[error]early\n");
        for i in 0..MAX_LINES_PER_STEP + 50 {
            raw.push_str(&format!("line {i}\n"));
        }
        raw.push_str("##[error]Process completed with exit code 1.\n");
        for i in 0..MAX_LOG_STEPS + 4 {
            raw.push_str(&format!("##[group]Run step {i}\n##[endgroup]\nok\n"));
        }
        let report = parse_actions_job_log(77, "abc123", raw.as_bytes());

        assert_eq!(report.steps.len(), MAX_LOG_STEPS);
        assert_eq!(report.steps_omitted, 5);
        let first = &report.steps[0];
        assert_eq!(first.name, "Run first");
        assert!(first.has_error && first.truncated);
        assert_eq!(first.lines.len(), MAX_LINES_PER_STEP);
        assert_eq!(first.lines[0], "##[error]early");
        assert_eq!(
            first.lines.last().unwrap(),
            "##[error]Process completed with exit code 1."
        );
        assert_eq!(
            report.steps.last().unwrap().name,
            format!("Run step {}", MAX_LOG_STEPS + 3)
        );
    }

    #[test]
    fn parse_actions_job_log_populates_structured_steps_from_groups() {
        let raw = concat!(
            "2026-03-01T12:00:00.0000000Z ##[group]Checkout\n",
            "2026-03-01T12:00:01.0000000Z \x1b[32mFetching repo\x1b[0m\n",
            "2026-03-01T12:00:02.0000000Z ##[endgroup]\n",
            "2026-03-01T12:00:03.0000000Z ##[group]Run cargo test\n",
            "2026-03-01T12:00:04.0000000Z running 1 test\n",
            "2026-03-01T12:00:05.0000000Z ##[error]Process completed with exit code 101.\n",
            "2026-03-01T12:00:06.0000000Z ##[endgroup]\n",
        );
        let report = parse_actions_job_log(77, "abc123", raw.as_bytes());
        assert!(report.available);
        assert_eq!(report.steps.len(), 2);
        assert_eq!(report.steps[0].name, "Checkout");
        assert!(!report.steps[0].has_error);
        assert_eq!(report.steps[0].lines, vec!["Fetching repo"]);
        assert_eq!(report.steps[1].name, "Run cargo test");
        assert!(report.steps[1].has_error);
        assert_eq!(report.steps[1].lines.len(), 2);
        assert!(report.steps[1].lines[1].contains("exit code 101"));
    }

    #[test]
    fn coordinator_log_cache_hits_and_evicts_lru_under_budget() {
        let dir = tempfile::tempdir().unwrap();
        let coord =
            PrCoordinator::with_cache_dir(dir.path().to_path_buf(), dir.path().join("cache"), 4096);

        let r1 = parse_actions_job_log(
            101,
            "head1",
            b"##[group]Build\n##[error]boom 1\n##[endgroup]\n",
        );
        coord.put_cached_check_run_logs(&r1);
        let hit = coord.get_cached_check_run_logs(101, "head1").unwrap();
        assert!(hit.cached);
        assert_eq!(hit.failed_steps[0].name, "Build");

        // Insert several larger logs to trigger LRU eviction under the 4096 byte budget.
        for id in 102..112 {
            let payload = format!(
                "##[group]Step {id}\n{}\n##[error]fail {id}\n",
                "x".repeat(800)
            );
            let rep = parse_actions_job_log(id, "head1", payload.as_bytes());
            coord.put_cached_check_run_logs(&rep);
        }
        assert!(
            coord.cached_bytes() <= 4096,
            "cache bytes {} must stay within 4096 budget",
            coord.cached_bytes()
        );
        assert!(
            coord.get_cached_check_run_logs(101, "head1").is_none(),
            "oldest log entry should have been evicted"
        );
        assert!(
            coord.get_cached_check_run_logs(111, "head1").is_some(),
            "newest log entry should remain cached"
        );
    }

    /// The merge gate refuses a pull request whose head is an unreviewed agent
    /// attempt while the review gate is on, and says so as the command gate
    /// would; any other head, or the gate off, is not its business.
    #[test]
    fn merge_review_gate_refuses_an_unreviewed_attempt_head_only_when_on() {
        let config_lock = crate::test_support::env::env_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&config_lock)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let dir = crate::test_support::git_repo();
        let profile = dir.path().join("profile.sqlite");
        let _profile = crate::workbench::review::use_test_profile(&profile);
        let repo = dir.path().to_str().unwrap();
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let key = crate::harness::review::common_dir(dir.path()).unwrap();

        crate::tool_config::set_review_gate(Some(&key), Some(false)).unwrap();
        enforce_merge_review_gate(repo, 42, "gitpulse/fix-1234abcd", oid)
            .expect("the review gate is off");

        crate::tool_config::set_review_gate(Some(&key), Some(true)).unwrap();
        enforce_merge_review_gate(repo, 42, "feature/normal-pr", oid)
            .expect("a head that is not an attempt is not judged");
        let refused = enforce_merge_review_gate(repo, 42, "gitpulse/fix-1234abcd", oid)
            .expect_err("an unreviewed attempt was merged through its pull request");
        assert!(
            refused
                .message()
                .contains(crate::harness::review::RULE_UNREVIEWED),
            "{}",
            refused.message()
        );
        let unread = enforce_merge_review_gate(repo, 42, "", oid)
            .expect_err("an unread head branch was merged with the gate on");
        assert!(
            unread
                .message()
                .contains(crate::harness::review::RULE_UNAVAILABLE),
            "{}",
            unread.message()
        );
    }
}
