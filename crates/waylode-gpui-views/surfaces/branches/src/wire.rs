// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the commands behind these views take and answer.
//!
//! Field names are those of the Rust types in `src-tauri/src`, so a host
//! adapter is a plain conversion.

use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! plain {
    ($($(#[$meta:meta])* pub struct $name:ident { $($(#[$fm:meta])* pub $field:ident: $ty:ty,)* })*) => {
        $(
            #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
            $(#[$meta])*
            pub struct $name { $($(#[$fm])* pub $field: $ty,)* }
        )*
    };
}

macro_rules! names {
    ($($(#[$meta:meta])* $case:literal $name:ident { $first:ident, $($variant:ident,)* })*) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
            #[serde(rename_all = $case)]
            pub enum $name { #[default] $first, $($variant,)* }
        )*
    };
}

names! {
    /// How the policy engine settled a command.
    "lowercase" PolicyStatus { Allowed, Demoted, Granted, Widened, Degraded, Warned, Blocked, Unchecked, }
    "lowercase" IndexAction { Stage, Unstage, }
    "snake_case" SkipReason { Oversized, BudgetExhausted, Unreadable, Database, CommitLimit, TimeLimit, Unsupported, }
    "lowercase" DiscardKind { Modified, Deleted, New, }
    "kebab-case" MergeMode { Default, FfOnly, NoFf, Squash, }
    "lowercase" StashAction { Apply, Pop, Drop, Branch, }
    "lowercase" TrustScope { None, Inert, Checkout, Repository, Folder, }
    "lowercase" PreflightStatus { Unchecked, Ok, Missing, Outdated, Broken, }
    "lowercase" IdentityScope { Repo, Global, }
    "lowercase" SignatureKind { Unknown, None, Pgp, Ssh, X509, Other, }
    /// What is in progress in the repository. The host sends the plain names.
    "PascalCase" OperationKind { Merge, SquashMerge, Rebase, RebaseApply, ApplyMailbox, CherryPick, Revert, Bisect, }
    "lowercase" OperationAction { Abort, Continue, Skip, }
    "PascalCase" PauseReason { Conflict, Edit, ExecFailed, }
    "snake_case" SignatureStatus { None, Good, Bad, GoodUnknownValidity, Expired, ExpiredKey, Revoked, CannotCheck, }
}

plain! {
    /// The policy decision that came with a command.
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
    /// A possible secret, by place. The secret itself never leaves the host.
    pub struct ShownHit {
        pub rule: String,
        pub path: String,
        pub line: u32,
    }
    pub struct ShownSkip {
        pub path: String,
        pub reason: SkipReason,
        pub bytes: Option<u64>,
    }
    /// What a secret scan showed. Sent back, it lets exactly this through.
    pub struct ShownFindings {
        pub hits: Vec<ShownHit>,
        pub hits_total: u64,
        pub skipped: Vec<ShownSkip>,
        pub skipped_total: u64,
        pub failure: Option<String>,
    }
    #[serde(rename_all = "camelCase")]
    pub struct CommitSessionContext {
        pub session_id: String,
        pub actor_kind: String,
        pub transcript_path: Option<String>,
        pub summary: Option<String>,
    }
    pub struct FileStatus {
        pub path: String,
        pub old_path: Option<String>,
        pub status_code: String,
        pub is_staged: bool,
        pub is_conflicted: bool,
        pub additions: usize,
        pub deletions: usize,
        pub staged_additions: Option<usize>,
        pub staged_deletions: Option<usize>,
        pub unstaged_additions: Option<usize>,
        pub unstaged_deletions: Option<usize>,
        pub warnings: Vec<String>,
    }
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
    pub struct BranchStatsUpdate {
        pub name: String,
        pub tip_commit_id: String,
        pub is_remote: bool,
        pub remote_name: Option<String>,
        pub additions: usize,
        pub deletions: usize,
        pub files_changed: usize,
        pub commits_ahead_of_base: usize,
        pub commits_behind_base: usize,
    }
    /// Churn of some branches. `capped` means that asking again gives more.
    pub struct BranchStatsReport {
        pub compared_to: String,
        pub updates: Vec<BranchStatsUpdate>,
        pub computed: usize,
        pub cached: usize,
        pub capped: bool,
        pub compute_failures: usize,
    }
    pub struct TagInfo {
        pub name: String,
        pub commit_id: String,
        pub message: Option<String>,
        pub commits_ahead_of_base: usize,
        pub commits_behind_base: usize,
        pub compared_to: Option<String>,
    }
    pub struct TagList {
        pub tags: Vec<TagInfo>,
        pub truncated: bool,
    }
    pub struct CommitSignatureCheck {
        pub signature: SignatureKind,
        pub status: SignatureStatus,
        pub key: String,
        pub signer: String,
    }
    pub struct CheckoutOutcome {
        pub detached: bool,
    }
    pub struct RepoOperation {
        pub kind: OperationKind,
        pub current_step: Option<usize>,
        pub total_steps: Option<usize>,
        pub head_ref: Option<String>,
        pub incoming_ref: Option<String>,
        pub conflicted_paths: Vec<String>,
        pub conflicted_total: usize,
        pub available: Vec<OperationAction>,
        #[serde(default)]
        pub pause_reason: Option<PauseReason>,
        #[serde(default)]
        pub warnings: Vec<String>,
    }
    pub struct ResolvedRepo {
        pub path: String,
        pub name: String,
        pub is_bare: bool,
        pub common_dir: Option<String>,
    }

    pub struct DiscardFile {
        pub path: String,
        pub kind: DiscardKind,
        pub token: String,
    }
    pub struct LeftFile {
        pub path: String,
        pub reason: String,
    }
    /// What a discard would take and what it would leave, read before asking.
    pub struct DiscardPlan {
        pub checkout: String,
        pub files: Vec<DiscardFile>,
        pub left: Vec<LeftFile>,
    }
    /// One file the person saw, in the state they saw it in.
    pub struct ShownFile {
        pub path: String,
        pub token: String,
    }
    /// `remaining: None` means Git could not be asked, not that none remain.
    pub struct Discarded {
        pub discarded: usize,
        pub new_files: usize,
        pub stash_message: String,
        pub stash_oid: Option<String>,
        pub holds_staged: bool,
        pub remaining: Option<Vec<String>>,
    }

    pub struct StashSaveOptions {
        pub include_untracked: bool,
        pub keep_index: bool,
        pub paths: Vec<String>,
        pub staged_only: bool,
    }
    pub struct StashEntry {
        pub index: usize,
        pub selector: String,
        pub oid: String,
        pub subject: String,
        pub message: String,
        pub branch: Option<String>,
        pub timestamp: i64,
    }
    pub struct StashList {
        pub entries: Vec<StashEntry>,
        pub truncated: bool,
    }
    pub struct StashesCleared {
        pub count: usize,
        pub backup: String,
    }
    pub struct StashBackup {
        pub reference: String,
        pub taken_at: i64,
        pub count: usize,
        pub missing: usize,
        pub problem: Option<String>,
    }
    pub struct StashBackups {
        pub backups: Vec<StashBackup>,
        pub truncated: bool,
    }
    pub struct StashesBroughtBack {
        pub count: usize,
    }
    pub struct DiffPayload {
        pub text: String,
        pub truncated: bool,
        pub truncation_reason: Option<String>,
    }

    pub struct TrustPreview {
        pub path: String,
        pub git_dir: String,
        pub common_dir: String,
        pub identity: String,
        pub scope: TrustScope,
        #[serde(default)]
        pub always_ask: bool,
        pub not_inert: Option<String>,
        pub worktrees: u32,
    }
    pub struct GitPreflight {
        pub status: PreflightStatus,
        pub version: Option<String>,
        pub message: Option<String>,
    }
    pub struct GitIdentity {
        pub name: Option<String>,
        pub email: Option<String>,
    }

    /// Tags a fetch would delete. `token` confirms this list and no other.
    pub struct PruneTagsPreview {
        pub remote: String,
        pub tags: Vec<String>,
        pub total: usize,
        pub token: String,
    }
    pub struct FetchOptions {
        pub prune: Option<bool>,
        pub tags: Option<bool>,
        pub prune_tags: Option<bool>,
        pub confirmed_prune_tags: Option<String>,
        pub deepen: Option<u32>,
        pub unshallow: Option<bool>,
    }
    pub struct PushDestination {
        pub remote: String,
        pub url: String,
    }
    pub struct RemoteInfo {
        pub name: String,
        pub fetch_url: Option<String>,
        pub push_url: Option<String>,
        pub has_credentials: bool,
        pub tracking_branches: usize,
        pub is_default: bool,
    }
    pub struct RemoteList {
        pub remotes: Vec<RemoteInfo>,
        pub truncated: bool,
    }

    /// Absent fields take the host's own defaults.
    pub struct DeadbranchConfig {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub days_threshold: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub include_remote: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub merged_only: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub check_squash: Option<bool>,
    }
    pub struct StaleBranchInfo {
        pub name: String,
        pub full_ref: String,
        pub short_name: String,
        pub remote_name: Option<String>,
        pub age_days: i64,
        pub severity: String,
        pub is_merged: bool,
        pub merged_by_tree: bool,
        pub upstream_gone: bool,
        pub is_remote: bool,
        pub is_protected: bool,
        pub is_wip: bool,
        pub is_current_or_worktree: bool,
        pub last_commit_sha: String,
        pub last_commit_timestamp: i64,
        pub last_author: String,
        pub last_summary: String,
    }
    pub struct DeadbranchScanResult {
        pub default_branch: String,
        pub branches: Vec<StaleBranchInfo>,
        pub total_scanned: usize,
        pub stale_count: usize,
        pub merged_count: usize,
        pub squash_merged_count: usize,
        pub warnings: Vec<String>,
        #[serde(default)]
        pub non_standard_refs: Option<Value>,
    }
    pub struct DeadbranchCleanResult {
        pub deleted: Vec<String>,
        pub failed: Vec<(String, String)>,
        pub backup_path: Option<String>,
        pub message: String,
    }
    pub struct DeadbranchBackupInfo {
        pub filename: String,
        pub path: String,
        pub timestamp: u64,
        pub branch_count: usize,
        pub repo_name: String,
    }
    pub struct DeadbranchRestoreResult {
        pub restored: Vec<String>,
        pub failed: Vec<(String, String)>,
        pub message: String,
    }

    pub struct BudgetReport {
        pub planned_by_harness: bool,
        pub before_tokens: i64,
        pub threshold_tokens: i64,
        pub insufficient: bool,
        pub calibration_samples: i64,
    }
    pub struct AiGeneration {
        pub text: String,
        pub reasoning: String,
        pub model: String,
        pub base_url: String,
        pub context_window: i64,
        pub context_source: String,
        pub prompt_tokens: i64,
        pub completion_tokens: i64,
        pub truncated: bool,
        pub diff_truncated: bool,
        pub diff_used_bytes: i64,
        pub diff_total_bytes: i64,
        pub budget: BudgetReport,
        pub warnings: Vec<String>,
        pub elapsed_ms: u64,
    }
    pub struct PreviewFileResult {
        pub file_path: String,
        pub available: bool,
        pub reason: Option<String>,
        pub report: Option<Value>,
    }
    pub struct PreviewOutcome {
        pub available: bool,
        pub binary: Option<String>,
        pub lookup: Option<String>,
        pub reason: Option<String>,
        pub files: Vec<PreviewFileResult>,
        pub cancelled: bool,
        #[serde(default)]
        pub truncated: bool,
        #[serde(default)]
        pub files_total: usize,
        #[serde(default)]
        pub files_omitted: usize,
    }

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
        #[serde(default)]
        pub is_cross_repository: bool,
        #[serde(default)]
        pub head_owner: String,
        #[serde(default)]
        pub head_oid: String,
        #[serde(default)]
        pub author: String,
        #[serde(default)]
        pub checks_passed: u32,
        #[serde(default)]
        pub checks_failed: u32,
        #[serde(default)]
        pub checks_pending: u32,
        #[serde(default)]
        pub checks_total: u32,
        #[serde(default)]
        pub checks_truncated: bool,
    }
    /// The part of `GitHubContext` that the branch list reads.
    pub struct GitHubContext {
        pub available: bool,
        #[serde(default)]
        pub remote_name: String,
        pub pull_requests: Vec<PullRequestInfo>,
        #[serde(default)]
        pub prs_truncated: bool,
        #[serde(default)]
        pub prs_error: Option<String>,
        pub error: Option<String>,
    }
}

/// The arguments of `cmd_commit`, and of `cmd_quick_commit`, which takes only
/// some of them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommitRequest {
    pub message: String,
    pub amend: bool,
    pub shown_findings: Option<ShownFindings>,
    pub no_verify: Option<bool>,
    pub session_context: Option<CommitSessionContext>,
    pub fixup_target: Option<String>,
    pub squash_target: Option<String>,
    pub signoff: Option<bool>,
    /// `None` is what Git is set up to do.
    pub sign: Option<bool>,
}

/// The arguments of `cmd_create_tag`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagRequest {
    pub tag_name: String,
    /// `None` is HEAD.
    pub commit_id: Option<String>,
    pub message: Option<String>,
    pub sign: Option<bool>,
    pub signing_key: Option<String>,
}

/// The arguments of `cmd_pull`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub rebase: Option<bool>,
    pub ff_only: Option<bool>,
    pub autostash: Option<bool>,
}

/// The arguments of `cmd_push`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PushRequest {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub force: Option<bool>,
    pub shown_findings: Option<ShownFindings>,
    /// The place the person agreed to. The host refuses any other.
    pub confirmed: Option<PushDestination>,
}

/// The arguments of `cmd_stash_action`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashRequest {
    pub action: StashAction,
    pub index: usize,
    pub expected_oid: String,
    pub restore_index: Option<bool>,
    pub branch_name: Option<String>,
}

/// One edit of the repository's remotes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RemoteChange {
    Add {
        name: String,
        url: String,
    },
    Remove {
        name: String,
    },
    Rename {
        name: String,
        new_name: String,
    },
    SetUrl {
        name: String,
        url: String,
        push: bool,
        drop_credentials: bool,
    },
    Prune {
        name: String,
    },
    ClearPushUrl {
        name: String,
    },
}

/// An answer with the policy decision that let it through.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

impl<T> Guarded<T> {
    /// What the in-memory backend answers.
    pub fn allowed(output: T) -> Self {
        Self {
            policy: PolicyVerdict::default(),
            output,
        }
    }
}

/// An `IpcError` whose kind the views act on. Every other error stays text.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// `secret_scan_blocked`, with what to send back to go on regardless.
    SecretScan {
        message: String,
        shown: ShownFindings,
    },
    /// `identity_missing`: Git has no name or email to commit with.
    IdentityMissing(String),
    /// `remote_cancelled`: the person stopped it, which is not a failure.
    Cancelled(String),
    /// `stale_stash`: the list moved under an entry's position.
    StaleStash(String),
}

impl Refusal {
    pub fn message(&self) -> &str {
        match self {
            Self::SecretScan { message, .. }
            | Self::IdentityMissing(message)
            | Self::Cancelled(message)
            | Self::StaleStash(message) => message,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome<T> {
    Done(Box<Guarded<T>>),
    Refused(Refusal),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enums_use_the_names_of_the_host() {
        let name = |value| serde_json::to_value(value).unwrap();
        assert_eq!(name(MergeMode::FfOnly), json!("ff-only"));
        assert_eq!(
            serde_json::to_value(SignatureStatus::GoodUnknownValidity).unwrap(),
            json!("good_unknown_validity")
        );
        assert_eq!(
            serde_json::to_value(StashAction::Pop).unwrap(),
            json!("pop")
        );
        assert_eq!(
            serde_json::to_value(RemoteChange::SetUrl {
                name: "origin".into(),
                url: "u".into(),
                push: true,
                drop_credentials: false
            })
            .unwrap(),
            json!({"kind": "seturl", "name": "origin", "url": "u", "push": true, "drop_credentials": false})
        );
    }

    #[test]
    fn a_session_is_sent_in_camel_case() {
        let value = serde_json::to_value(CommitSessionContext {
            session_id: "s".into(),
            actor_kind: "claude".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(value["sessionId"], "s");
        assert_eq!(value["actorKind"], "claude");
    }

    #[test]
    fn an_unset_cleanup_option_is_left_to_the_host() {
        let value = serde_json::to_value(DeadbranchConfig {
            days_threshold: Some(30),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(value, json!({"days_threshold": 30}));
    }
}
