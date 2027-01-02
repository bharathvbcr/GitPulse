// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the host answers, with the field names of the Rust types behind its commands.

mod common;
mod firebase;
mod forge;
mod pulls;
mod review;

pub use common::*;
pub use firebase::*;
pub use forge::*;
pub use pulls::*;
pub use review::*;

use serde::{Deserialize, Serialize};

/// The policy gate's decision on one command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyStatus {
    Allowed,
    Demoted,
    Granted,
    Widened,
    Degraded,
    Warned,
    Blocked,
    #[default]
    Unchecked,
}

/// What a command did, with the verdict it ran under.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

/// How a workflow run ended, as the host decided it. A word this build does
/// not know is `Unknown`, never a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    InFlight,
    Passed,
    Failed,
    Cancelled,
    NeedsPerson,
    #[default]
    #[serde(other)]
    Unknown,
}

/// A conflict the host can settle by itself, and how.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutoResolvedFile {
    pub path: String,
    pub tier: String,
}

/// Where App Hosting says a rollout is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RolloutState {
    #[default]
    Unspecified,
    Queued,
    PendingBuild,
    Progressing,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    Unrecognised {
        raw: String,
    },
}

/// A change to a pull request, as `cmd_github_pr_action` takes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrAction {
    Create(CreateAction),
    Review {
        number: u64,
        verdict: PrReviewVerdict,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comments: Vec<PrReviewComment>,
    },
    Merge {
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: String,
        #[serde(default, skip_serializing_if = "is_false")]
        override_preflight: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        override_reason: Option<String>,
    },
    Comment {
        number: u64,
        body: String,
    },
    ToggleChecklistItem {
        number: u64,
        item_index: u64,
        expected_checked: bool,
        expected_body: String,
        item_label: String,
    },
    ReplyThread {
        number: u64,
        thread_id: String,
        body: String,
    },
    ResolveThread {
        number: u64,
        thread_id: String,
        resolved: bool,
    },
    Ready {
        number: u64,
        #[serde(default, skip_serializing_if = "is_false")]
        undo: bool,
    },
    Edit(EditAction),
    Close {
        number: u64,
    },
    Reopen {
        number: u64,
    },
    UpdateBranch {
        number: u64,
        #[serde(default, skip_serializing_if = "is_false")]
        rebase: bool,
    },
    EnableAutoMerge {
        number: u64,
        method: PrMergeMethod,
        head_oid: String,
        #[serde(default, skip_serializing_if = "is_false")]
        override_preflight: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        override_reason: Option<String>,
    },
    DisableAutoMerge {
        number: u64,
    },
    SetFileViewed {
        number: u64,
        pull_request_id: String,
        path: String,
        viewed: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CreateAction {
    pub title: String,
    pub body: String,
    pub base: String,
    pub draft: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub override_preflight: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_remote: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EditAction {
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// A pull request in its own worktree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrWorktreeOpened {
    pub path: String,
    pub branch: String,
    pub reused: bool,
    pub head_oid: String,
    pub cross_repository: bool,
    pub head_ref: String,
    pub head_owner: String,
    pub created: Option<WorktreeCreated>,
    pub update_error: Option<String>,
}

/// The parts of a new worktree's answer a notice is made from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorktreeCreated {
    pub path: String,
    #[serde(default)]
    pub cache_error: Option<String>,
    #[serde(default)]
    pub clone_budget: Option<String>,
    #[serde(default)]
    pub hook_error: Option<String>,
    #[serde(default)]
    pub hook_notice: Option<String>,
    #[serde(default)]
    pub low_disk: Option<LowDisk>,
    #[serde(default)]
    pub disk_unknown: bool,
    #[serde(default)]
    pub devmap: Option<DevmapSeed>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LowDisk {
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DevmapSeed {
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Where a push of one branch goes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PushDestination {
    pub remote: String,
    pub url: String,
}

/// What the secret scan found, as its refusal lists it. Handed back unread when
/// a person publishes past it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShownFindings(pub serde_json::Value);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileBlob {
    pub path: String,
    pub is_binary: bool,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub invalid_utf8_bytes: u64,
    #[serde(default)]
    pub disk_base: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedFile {
    pub disk_base: String,
}

/// The diff a model review reads, by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    PullRequest { number: u64, head_oid: String },
}

/// The model that wrote a review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AiGeneration {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub diff_truncated: bool,
    #[serde(default)]
    pub diff_used_bytes: u64,
    #[serde(default)]
    pub diff_total_bytes: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Whether a model can answer, and which one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AiReadiness {
    pub ready: bool,
    /// The Claude API, rather than a model on this computer.
    pub cloud: bool,
    /// Manvi carries the request, rather than Waylode's own local client.
    pub via_manvi: bool,
    pub model: String,
    pub reason: String,
}

/// A card of the task board, as far as importing an issue needs it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskCard {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub archived: bool,
}

/// A task to be made, with the fields the board's store takes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskDraft {
    pub title: String,
    pub description: String,
    pub kind: String,
    pub status: String,
    pub priority: u8,
    pub severity: Option<String>,
    pub labels: Vec<String>,
    pub repository_id: String,
    pub acceptance_criteria: Vec<String>,
}
