// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Branches, the chains they form, and the pull requests on them.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackedBranchNode {
    pub branch_name: String,
    pub tip_commit_id: String,
    pub parent_branch_name: Option<String>,
    pub child_branch_names: Vec<String>,
    pub commit_count_ahead_of_parent: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchAncestryChain {
    pub current_branch: String,
    pub root_branch: String,
    pub breadcrumb_chain: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackHierarchyPayload {
    pub nodes: Vec<StackedBranchNode>,
    pub default_branch: String,
    pub breadcrumb: BranchAncestryChain,
    pub unresolved_branches: usize,
    pub walk_incomplete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub tip_commit_id: String,
    pub ahead_count: usize,
    pub behind_count: usize,
    pub upstream: Option<String>,
    pub is_default: bool,
    pub is_gone: bool,
    pub last_commit_timestamp: i64,
    pub last_author: String,
    pub last_summary: String,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
    pub additions: usize,
    pub deletions: usize,
    pub files_changed: usize,
    pub compared_to: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckoutOutcome {
    pub detached: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushDestination {
    pub remote: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubWriteTarget {
    pub repository: String,
    pub apart_from_origin: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PullRequestInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub is_draft: bool,
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
    pub review_decision: String,
    pub first_review_at: String,
    pub is_cross_repository: bool,
    pub head_owner: String,
    pub head_oid: String,
    pub author: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    pub assignees: Vec<String>,
    pub labels: Vec<String>,
    pub checks_passed: u32,
    pub checks_failed: u32,
    pub checks_pending: u32,
    pub checks_total: u32,
    pub checks_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IssueInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub author: String,
    pub labels: Vec<String>,
    pub updated_at: String,
    pub assignees: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowRunInfo {
    pub id: u64,
    pub name: String,
    pub title: String,
    pub status: String,
    pub conclusion: String,
    pub head_branch: String,
    pub url: String,
    pub created_at: String,
    pub started_at: String,
    pub updated_at: String,
    pub head_sha: String,
    pub event: String,
    pub outcome: RunOutcome,
}

/// What a run came to, decided by the host (`github/outcome.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    InFlight,
    Passed,
    Failed,
    Cancelled,
    NeedsPerson,
    #[default]
    Unknown,
}

/// Parts of `GitHubContext` these views read. A read that failed arrives in
/// `error`, never as an empty list alone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubContext {
    pub available: bool,
    pub cli_present: bool,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    pub remote_name: String,
    pub viewer_login: Option<String>,
    pub pull_requests: Vec<PullRequestInfo>,
    pub prs_truncated: bool,
    pub prs_total_count: Option<u64>,
    pub prs_error: Option<String>,
    pub issues: Vec<IssueInfo>,
    pub issues_truncated: bool,
    pub issues_error: Option<String>,
    pub workflow_runs: Vec<WorkflowRunInfo>,
    pub runs_error: Option<String>,
    pub runs_truncated: bool,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PullRequestDetail {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub body: String,
    pub body_truncated: bool,
    pub repository: String,
}

/// The two writes a stack makes. The host has more kinds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrAction {
    Create {
        title: String,
        body: String,
        base: String,
        draft: bool,
        #[serde(default)]
        head: Option<String>,
        #[serde(default)]
        head_remote: Option<String>,
    },
    Edit {
        number: u64,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        base: Option<String>,
        #[serde(default)]
        body: Option<String>,
        /// The body the change was made from. The host refuses when it moved.
        #[serde(default)]
        expected_body: Option<String>,
    },
}
