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

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_reader::GitReader;
use crate::ipc_error::CommandError;

use super::client::{self, NotAskedReason, Outcome, UnavailableReason};
use super::{now_rfc3339, record, request, ASK_DEADLINE};

/// Maximum changed files included in the triage report and advisor context.
pub const MAX_REPORT_FILES: usize = 64;
/// Maximum changed files queried against DevMap impact to bound local latency.
pub const MAX_IMPACT_FILES: usize = 16;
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
    pub backend: Option<String>,
    pub latency_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTriageReport {
    /// Deterministic local risk level: `"low"` | `"medium"` | `"high"`.
    pub deterministic_risk: String,
    pub reasons: Vec<String>,
    pub diff: PrTriageDiffScope,
    pub collisions: PrTriageCollisionSummary,
    pub impact: PrTriageImpactSummary,
    pub advisor: PrTriageAdvisor,
    pub generated_at: String,
}

/// Inputs for local-first PR or branch triage.
#[derive(Debug, Clone, Default)]
pub struct PrTriageRequest<'a> {
    pub base_ref: Option<&'a str>,
    pub head_ref: Option<&'a str>,
    pub paths: Option<&'a [String]>,
}

/// Runs deterministic local PR triage and, if `ask_on_pr_triage` is enabled in
/// `tool_config`, consults the local Lappi Unix socket within [`ASK_DEADLINE`].
pub fn triage_pr(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
) -> Result<PrTriageReport, CommandError> {
    let settings = crate::tool_config::lappi_settings();
    let socket = settings
        .ask_on_pr_triage
        .then(client::socket_path)
        .flatten();
    triage_pr_with_options(
        repo_path,
        req,
        settings.ask_on_pr_triage,
        socket.as_deref(),
        ASK_DEADLINE,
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
    let diff = collect_diff_scope(repo_path, req)?;
    let changed_paths: Vec<String> = diff.files.iter().map(|file| file.path.clone()).collect();
    let collisions = collect_collisions(repo_path, &changed_paths);
    let impact = collect_impact(repo_path, &changed_paths);
    let (deterministic_risk, reasons) = compute_deterministic_risk(&diff, &collisions, &impact);

    let advisor = if !ask_advisor {
        PrTriageAdvisor {
            enabled: false,
            status: "disabled".to_string(),
            reason: Some(NotAskedReason::Disabled.as_str().to_string()),
            advisory_label: None,
            backend: None,
            latency_ms: None,
        }
    } else {
        let context_bytes = build_redacted_advisor_context(
            &deterministic_risk,
            &reasons,
            &diff,
            &collisions,
            &impact,
        );
        consult_pr_triage_advisor(true, socket, deadline, &context_bytes)
    };

    Ok(PrTriageReport {
        deterministic_risk,
        reasons,
        diff,
        collisions,
        impact,
        advisor,
        generated_at: now_rfc3339(),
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
    if !enabled {
        return PrTriageAdvisor {
            enabled: false,
            status: "disabled".to_string(),
            reason: Some(NotAskedReason::Disabled.as_str().to_string()),
            advisory_label: None,
            backend: None,
            latency_ms: None,
        };
    }

    let record_id = match record::new_record_id() {
        Ok(id) => id,
        Err(_) => {
            return PrTriageAdvisor {
                enabled: true,
                status: "not_asked".to_string(),
                reason: Some(NotAskedReason::NoRecordId.as_str().to_string()),
                advisory_label: None,
                backend: None,
                latency_ms: None,
            };
        }
    };

    let line = match request::pr_triage_request(context, &record_id) {
        Ok(line) => line,
        Err(reason) => {
            return PrTriageAdvisor {
                enabled: true,
                status: "not_asked".to_string(),
                reason: Some(reason.as_str().to_string()),
                advisory_label: None,
                backend: None,
                latency_ms: None,
            };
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

    advisor_from_outcome(&outcome, latency_ms)
}

fn advisor_from_outcome(outcome: &Outcome, latency_ms: Option<u64>) -> PrTriageAdvisor {
    match outcome {
        Outcome::ModelAnswered { backend, .. } => {
            let advisory_label = outcome
                .chosen(request::PR_TRIAGE_SLOT)
                .and_then(|chosen| {
                    request::PR_TRIAGE_PRIORITIES
                        .iter()
                        .copied()
                        .find(|known| *known == chosen)
                })
                .map(str::to_string);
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
                backend: Some(backend.clone()),
                latency_ms,
            }
        }
        Outcome::ModelAbstained { backend, .. } => PrTriageAdvisor {
            enabled: true,
            status: "abstained".to_string(),
            reason: None,
            advisory_label: None,
            backend: Some(backend.clone()),
            latency_ms,
        },
        Outcome::RequestRefused { kind } => PrTriageAdvisor {
            enabled: true,
            status: "refused".to_string(),
            reason: Some(kind.clone()),
            advisory_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::BackendFailed { kind } => PrTriageAdvisor {
            enabled: true,
            status: "backend_failed".to_string(),
            reason: Some(kind.clone()),
            advisory_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::Unavailable { reason } => PrTriageAdvisor {
            enabled: true,
            status: "unavailable".to_string(),
            reason: Some(reason.as_str().to_string()),
            advisory_label: None,
            backend: None,
            latency_ms,
        },
        Outcome::NotAsked { reason } => PrTriageAdvisor {
            enabled: true,
            status: "not_asked".to_string(),
            reason: Some(reason.as_str().to_string()),
            advisory_label: None,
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

fn collect_diff_scope(
    repo_path: &str,
    req: &PrTriageRequest<'_>,
) -> Result<PrTriageDiffScope, CommandError> {
    let repo = validate_repo(repo_path)?;
    let base_ref = req
        .base_ref
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let head_ref = req
        .head_ref
        .map(str::trim)
        .filter(|value| !value.is_empty());

    // 1. Prefer deterministic local branch/ref comparison when both refs exist locally.
    if let (Some(base), Some(head)) = (base_ref, head_ref) {
        if let (Some(base_oid), Some(head_oid)) = (
            resolve_local_ref(&repo, base),
            resolve_local_ref(&repo, head),
        ) {
            if let Ok(compare) = GitReader::get_compare_files(repo_path, &base_oid, &head_oid) {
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
                return Ok(PrTriageDiffScope {
                    source: "branch_diff".to_string(),
                    base_ref: Some(base.to_string()),
                    head_ref: Some(head.to_string()),
                    file_count: total_count,
                    additions: total_additions,
                    deletions: total_deletions,
                    truncated: compare.truncated || compare.files.len() > MAX_REPORT_FILES,
                    files,
                });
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
            return Ok(PrTriageDiffScope {
                source: "pr_paths".to_string(),
                base_ref: base_ref.map(str::to_string),
                head_ref: head_ref.map(str::to_string),
                file_count: total_count,
                additions: 0,
                deletions: 0,
                truncated,
                files,
            });
        }
    }

    // 3. Fallback to local working-tree changes when triaging the active worktree.
    if base_ref.is_none() && head_ref.is_none() {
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
            return Ok(PrTriageDiffScope {
                source: "working_tree".to_string(),
                base_ref: None,
                head_ref: None,
                file_count: total_count,
                additions: total_additions,
                deletions: total_deletions,
                truncated,
                files,
            });
        }
    }

    Ok(PrTriageDiffScope {
        source: "empty".to_string(),
        base_ref: base_ref.map(str::to_string),
        head_ref: head_ref.map(str::to_string),
        file_count: 0,
        additions: 0,
        deletions: 0,
        truncated: false,
        files: Vec::new(),
    })
}

fn collect_collisions(repo_path: &str, changed_paths: &[String]) -> PrTriageCollisionSummary {
    let risk = crate::insights::collision_risk(repo_path);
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
        scan_error: (!risk.error.is_empty()).then_some(risk.error),
        overlapping_pr_files,
        repo_overlapping_files: risk.overlapping_files,
        worktrees_involved: risk.worktrees_involved,
        scanned_worktrees: risk.scanned_worktrees,
        truncated,
        items: matched,
    }
}

fn collect_impact(repo_path: &str, changed_paths: &[String]) -> PrTriageImpactSummary {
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

    let to_check = changed_paths.iter().take(MAX_IMPACT_FILES);
    let skipped_files =
        u32::try_from(changed_paths.len().saturating_sub(MAX_IMPACT_FILES)).unwrap_or(u32::MAX);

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
    impact: &PrTriageImpactSummary,
) -> (String, Vec<String>) {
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
/// Only structural triage facts (paths, line counts, collision counts, impact
/// counts, and deterministic reasons) are included — never raw patch bodies —
/// and every string passes [`crate::ledger::redact::text`].
fn build_redacted_advisor_context(
    deterministic_risk: &str,
    reasons: &[String],
    diff: &PrTriageDiffScope,
    collisions: &PrTriageCollisionSummary,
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
            "total_impacted_files": impact.total_impacted_files,
            "truncated": true,
        });
        bytes = serde_json::to_vec(&minimal).unwrap_or_else(|_| b"{}".to_vec());
    }
    bytes
}
