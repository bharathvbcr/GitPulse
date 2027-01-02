// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local triage and the two reviews a model writes.

use super::AiGeneration;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageDiffFile {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageDiffScope {
    pub source: String,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub file_count: u64,
    pub additions: u64,
    pub deletions: u64,
    pub truncated: bool,
    pub files: Vec<PrTriageDiffFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageCollisionItem {
    pub path: String,
    pub worktree_count: u64,
    pub branches: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageCollisionSummary {
    pub scan_ok: bool,
    pub scan_error: Option<String>,
    pub overlapping_pr_files: u64,
    pub repo_overlapping_files: u64,
    pub worktrees_involved: u64,
    pub scanned_worktrees: u64,
    pub truncated: bool,
    pub items: Vec<PrTriageCollisionItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageStackConflictItem {
    pub pr_number: u64,
    pub ref_name: String,
    pub overlapping_files: u64,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageStackConflictSummary {
    pub scanned_prs: u64,
    pub conflicting_prs: u64,
    pub overlapping_files: u64,
    pub truncated: bool,
    pub items: Vec<PrTriageStackConflictItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageImpactItem {
    pub path: String,
    pub impacted_edges: u64,
    pub impacted_files: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageImpactSummary {
    pub available: bool,
    pub reason: Option<String>,
    pub checked_files: u64,
    pub skipped_files: u64,
    pub total_impacted_edges: u64,
    pub total_impacted_files: u64,
    pub items: Vec<PrTriageImpactItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageAdvisor {
    pub enabled: bool,
    pub status: String,
    pub reason: Option<String>,
    pub advisory_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_conflict_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_route_label: Option<String>,
    pub backend: Option<String>,
    pub latency_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageReport {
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageBatchItemInput {
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageBatchEntry {
    pub number: u64,
    pub head_oid: Option<String>,
    pub deterministic_risk: String,
    pub reasons: Vec<String>,
    pub diff_source: String,
    pub file_count: u64,
    pub additions: u64,
    pub deletions: u64,
    pub overlapping_pr_files: u64,
    pub stack_conflict_prs: u64,
    pub stack_conflict_files: u64,
    pub impact_available: bool,
    pub total_impacted_files: u64,
    pub total_impacted_edges: u64,
    pub budget_exhausted: bool,
    pub advisor_status: String,
    pub advisory_label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTriageBatchReport {
    pub items: Vec<PrTriageBatchEntry>,
    pub triaged_count: u64,
    pub budget_exhausted: bool,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub generated_at: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReviewSeverity {
    #[default]
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReviewAnchor {
    #[default]
    Line,
    File,
    General,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AiReviewFinding {
    pub id: String,
    pub file_path: String,
    pub start_line: Option<u64>,
    pub end_line: Option<u64>,
    pub side: String,
    pub severity: AiReviewSeverity,
    pub category: String,
    pub title: String,
    pub body: String,
    pub suggestion: Option<String>,
    pub anchor: AiReviewAnchor,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AiReview {
    pub summary: String,
    pub findings: Vec<AiReviewFinding>,
    pub generation: AiGeneration,
    pub skipped_files: Vec<String>,
    pub skipped_total: u64,
    pub unparsed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ManviReviewTarget {
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ManviReviewFinding {
    pub severity: AiReviewSeverity,
    pub summary: String,
    pub note: String,
    pub quote: String,
    pub persona: String,
    pub path: String,
    pub line: Option<u64>,
    pub line_at_head: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ManviReviewOmission {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ManviReview {
    pub number: u64,
    pub head_oid: String,
    pub target: ManviReviewTarget,
    pub recommendation: Option<String>,
    pub withheld: Option<String>,
    pub summary: String,
    pub findings: Vec<ManviReviewFinding>,
    pub files_reviewed: u64,
    pub files_omitted: Vec<ManviReviewOmission>,
    pub spent_usd: Option<f64>,
    pub warnings: Vec<String>,
}
