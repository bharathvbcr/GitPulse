// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Best-of-N races and campaigns (`engine/best_of_n.rs`, `campaigns/commands.rs`).

use super::worktree::MergeTeardownResult;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BestOfNCandidateSpec {
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BestOfNCandidateResult {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch: String,
    pub worktree_path: String,
    pub status: String,
    pub ci_passed: Option<bool>,
    pub ci_narrowed: bool,
    pub own_checks: Option<String>,
    pub edits_withheld: Option<String>,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub dirty_files: usize,
    pub dirty_unknown: bool,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
    pub saved_refs: Vec<String>,
    pub saved_files: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BestOfNRaceView {
    pub id: String,
    pub repo_path: String,
    pub base_oid: String,
    pub title: String,
    pub prompt: String,
    pub status: String,
    pub winner_id: Option<String>,
    pub created_at: String,
    pub candidates: Vec<BestOfNCandidateResult>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComparisonRow {
    pub rank: usize,
    pub candidate_id: String,
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch: String,
    pub status: String,
    pub ci_passed: Option<bool>,
    pub ci_summary: String,
    pub ci_narrowed: bool,
    pub own_checks: Option<String>,
    pub edits_withheld: Option<String>,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub dirty_files: usize,
    pub dirty_unknown: bool,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
    pub rationale: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComparisonMatrix {
    pub race_id: String,
    pub title: String,
    pub prompt: String,
    pub recommended_winner_id: Option<String>,
    pub tie_break_rule: String,
    pub rows: Vec<ComparisonRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetiredCandidateOutcome {
    pub candidate_id: String,
    pub branch: String,
    pub worktree_path: String,
    pub worktree_removed: bool,
    pub branch_deleted: bool,
    pub error: Option<String>,
    pub saved_refs: Vec<String>,
    pub saved_files: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromotionReport {
    pub race_id: String,
    pub winner_id: String,
    pub winner_branch: String,
    pub target_branch: String,
    pub merge: MergeTeardownResult,
    pub retired: Vec<RetiredCandidateOutcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BestOfNPromoteResponse {
    pub race: BestOfNRaceView,
    pub report: PromotionReport,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CampaignNodeSpec {
    pub id: String,
    pub title: String,
    pub task_id: Option<String>,
    pub depends_on: Vec<String>,
    pub launcher: String,
    pub role: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CampaignNodeView {
    pub id: String,
    pub title: String,
    pub task_id: Option<String>,
    pub depends_on: Vec<String>,
    pub launcher: String,
    pub role: String,
    pub status: String,
    pub error: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CampaignDagView {
    pub id: String,
    pub repo_path: String,
    pub title: String,
    pub status: String,
    pub max_parallel: usize,
    pub created_at: String,
    pub nodes: Vec<CampaignNodeView>,
    pub target_branch: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgreedNode {
    pub id: String,
    pub title: String,
    pub launcher: String,
    pub role: String,
}

/// What the person was shown when they allowed the campaign.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgreedCampaign {
    pub title: String,
    pub target_branch: Option<String>,
    pub nodes: Vec<AgreedNode>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayBundleExport {
    pub bundle_id: String,
    pub campaign_id: String,
    pub node_id: String,
    pub base_sha: String,
    pub redacted_secrets_count: usize,
    pub bundle_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitFileChange {
    pub path: String,
    pub status_code: String,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompareFiles {
    pub files: Vec<CommitFileChange>,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
}
