// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Types the commands of other modules share: verdicts, branches, issues, releases.

use super::PolicyStatus;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PolicyVerdict {
    pub status: PolicyStatus,
    pub checked: bool,
    pub target: String,
    pub rule: String,
    pub severity: String,
    pub reason: String,
    pub demoted: String,
    pub grant_id: String,
    pub granted_by: String,
    pub widened: String,
    pub degraded: Vec<String>,
    pub task_id: String,
    pub detail: String,
    pub detail_code: String,
    #[serde(default)]
    pub ticket_id: String,
    #[serde(default)]
    pub key_id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSeverity {
    #[default]
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommitMessageFinding {
    pub commit_id: String,
    pub short_id: String,
    pub subject: String,
    pub severity: ReviewSeverity,
    pub code: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommitReviewReport {
    pub range: String,
    pub total_commits: u64,
    pub reviewed_commits: u64,
    pub truncated: bool,
    pub conventional_commits: u64,
    pub issue_linked_commits: u64,
    pub findings: Vec<CommitMessageFinding>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IssueInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub labels: Vec<String>,
    pub updated_at: String,
    pub author: String,
    #[serde(default)]
    pub assignees: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub name: String,
    pub is_draft: bool,
    pub is_prerelease: bool,
    pub is_latest: bool,
    pub published_at: String,
    pub created_at: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleasePublishResult {
    pub tag: String,
    pub remote: String,
    pub created_tag: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_policy: Option<PolicyVerdict>,
    pub output: String,
}

/// A tag of the repository. The command also sends what it points at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagList {
    pub tags: Vec<TagInfo>,
    pub truncated: bool,
}

/// A file with changes that are not committed. The command also sends which.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStatus {
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    pub tip_commit_id: String,
    pub ahead_count: u64,
    pub behind_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub is_default: bool,
    pub is_gone: bool,
    pub last_commit_timestamp: i64,
    pub last_author: String,
    pub last_summary: String,
    pub commits_ahead_of_base: u64,
    pub commits_behind_base: u64,
    pub additions: u64,
    pub deletions: u64,
    pub files_changed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared_to: Option<String>,
}
