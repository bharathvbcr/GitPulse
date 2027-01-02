// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Everything the surface asks of its host.
//!
//! Each method is one command of the app and blocks, so it is called off the
//! main thread. `repo` is always the path of the checkout on screen.

use std::collections::BTreeMap;

use crate::memory::MemoryBackend;
use crate::wire::*;

/// Why a change was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteError {
    pub message: String,
    /// Manvi refused it, by this rule (`detail.manvi_rule`). Nothing was sent,
    /// and the person can still do it on GitHub.
    pub manvi_rule: Option<String>,
}

impl From<String> for WriteError {
    fn from(message: String) -> Self {
        Self {
            message,
            manvi_rule: None,
        }
    }
}

/// What a publish did.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Publish {
    Done(Guarded<ReleasePublishResult>),
    /// The secret scan stopped it (`secret_scan_blocked`). Publishing past it
    /// hands back exactly what was shown.
    Blocked {
        message: String,
        shown: ShownFindings,
    },
}

/// Sign the release tag, with this key or with the one Git is set up with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignTag {
    pub key: Option<String>,
}

/// The pull requests a merge plan is made for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanRequest {
    pub base_ref: Option<String>,
    pub merge_method: PrMergeMethod,
    pub delete_branch: bool,
    pub dependency_policy: PrDependencyPolicy,
}

/// A plan a person approved, by its hash.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanRun {
    pub plan_hash: String,
    pub approval_receipt: String,
    pub approved_by: Option<String>,
    pub request: PlanRequest,
    /// The heads that were on screen, by pull request.
    pub expected_head_shas: BTreeMap<u64, String>,
}

macro_rules! commands {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ok:ty, $err:ty;)*) => {
        pub trait GitHubBackend: Send + Sync {
            $($(#[$doc])* fn $name(&self, $($arg: $ty),*) -> Result<$ok, $err>;)*
        }

        impl GitHubBackend for MemoryBackend {
            $(fn $name(&self, $($arg: $ty),*) -> Result<$ok, $err> {
                let arguments: Vec<String> = vec![$(format!("{:?}", $arg)),*];
                self.answer(stringify!($name), arguments)
            })*
        }
    };
}

commands! {
    /// `cmd_github_context`
    fn context(repo: &str) -> GitHubContext, String;
    /// `cmd_github_runs`
    fn runs(repo: &str) -> GitHubRunsReport, String;
    /// `cmd_github_workflows`
    fn workflows(repo: &str) -> WorkflowsReport, String;
    /// `cmd_github_write_target`: where a change would go right now.
    fn write_target(repo: &str) -> GitHubWriteTarget, String;
    /// `cmd_github_set_default_remote`
    fn set_default_remote(repo: &str, name: &str) -> Guarded<String>, String;
    /// `cmd_list_branches`
    fn branches(repo: &str) -> Vec<BranchInfo>, String;

    /// `cmd_github_pr_page`
    fn pr_page(repo: &str, state: PrState, cursor: Option<&str>, page_size: usize) -> PullRequestPage, String;
    /// `cmd_github_pr_search`
    fn pr_search(repo: &str, state: PrState, search: &str) -> PullRequestSearch, String;
    /// `cmd_github_cross_repo_inbox`
    fn inbox(scope: CrossRepoInboxScope, limit: usize) -> CrossRepoPrInbox, String;
    /// `cmd_github_review_requests`: in every repository, asked of me or my teams.
    fn review_requests() -> ReviewRequestInbox, String;
    /// `cmd_github_pr_order`
    fn pr_order(repo: &str) -> PrOrderReport, String;
    /// `cmd_lappi_pr_triage`, for one pull request at the head on screen or for
    /// a branch without one, and the files it changes when they were read already.
    fn triage(repo: &str, number: Option<u64>, base_ref: &str, head_ref: &str, head_oid: Option<&str>, paths: Option<&[String]>) -> PrTriageReport, String;
    /// `cmd_lappi_pr_triage_batch`
    fn triage_batch(repo: &str, prs: &[PrTriageBatchItemInput]) -> PrTriageBatchReport, String;

    /// `cmd_github_pr_view`
    fn pr_view(repo: &str, number: u64) -> PullRequestDetail, String;
    /// `cmd_github_pr_timeline`
    fn pr_timeline(repo: &str, number: u64, after: Option<&str>) -> PullRequestTimelinePage, String;
    /// `cmd_github_pr_threads`
    fn pr_threads(repo: &str, number: u64) -> PullRequestThreadsReport, String;
    /// `cmd_github_pr_diff`
    fn pr_diff(repo: &str, number: u64) -> PullRequestDiff, String;
    /// `cmd_github_pr_files`
    fn pr_files(repo: &str, number: u64, page: u32) -> PullRequestFilesPage, String;
    /// `cmd_github_pr_file_diff`
    fn pr_file_diff(repo: &str, number: u64, path: &str) -> PullRequestFileDiff, String;
    /// `cmd_github_pr_commits`
    fn pr_commits(repo: &str, number: u64) -> PullRequestCommitsReport, String;
    /// `cmd_github_pr_compare`
    fn pr_compare(repo: &str, base: &str, head: &str) -> PullRequestCompare, String;
    /// `cmd_github_pr_file_content`
    fn pr_file_content(repo: &str, path: &str, ref_name: &str, blob_sha: Option<&str>) -> PullRequestFileContent, String;
    /// `cmd_github_pr_check_annotations`
    fn check_annotations(repo: &str, check_run_id: u64) -> CheckRunAnnotationsReport, String;
    /// `cmd_github_pr_check_logs`
    fn check_logs(repo: &str, check_run_id: u64, head_oid: &str, is_actions_job: bool) -> CheckRunLogsReport, String;
    /// `cmd_github_pr_preflight`
    fn preflight(repo: &str, number: Option<u64>, base_ref: Option<&str>, head_ref: Option<&str>) -> PrPreflightReport, String;
    /// `cmd_github_pr_viewed_files`
    fn viewed_files(repo: &str, number: u64) -> PullRequestViewedFiles, String;

    /// `cmd_github_pr_action`. `repository` is the one the change was decided
    /// on; the host refuses when the checkout now points at another.
    fn pr_action(repo: &str, action: &PrAction, repository: &str) -> Guarded<String>, WriteError;
    /// `cmd_github_pr_create_check`: the local checks of a create, before a push.
    fn pr_create_check(repo: &str, action: &PrAction, repository: &str, base_is_pushed: bool) -> (), WriteError;
    /// `cmd_github_checkout_pr`
    fn checkout_pr(repo: &str, number: u64, repository: &str) -> Guarded<String>, String;
    /// `cmd_github_open_pr_worktree`
    fn open_pr_worktree(repo: &str, number: u64, repository: &str) -> Guarded<PrWorktreeOpened>, String;

    /// `cmd_github_pr_templates`
    fn pr_templates(repo: &str) -> Vec<PrTemplateInfo>, String;
    /// `cmd_github_pr_fill_from_commits`
    fn pr_fill_from_commits(repo: &str, base: &str, head: &str) -> PrDraftSuggestion, String;
    /// `cmd_github_generate_pr_draft`
    fn generate_pr_draft(repo: &str, base: &str, head: &str) -> PrDraftSuggestion, String;
    /// `cmd_push_destination`
    fn push_destination(repo: &str, branch: &str, remote: Option<&str>) -> PushDestination, String;
    /// `cmd_push`, to the destination that was shown.
    fn push(repo: &str, branch: &str, confirmed: &PushDestination) -> Guarded<String>, String;

    /// `cmd_github_pr_sync_refs`. Offline it only counts what was fetched before.
    fn sync_refs(repo: &str, offline: bool) -> PrSyncResult, String;
    /// `cmd_github_pr_cluster`
    fn cluster(repo: &str, base_ref: Option<&str>) -> PrClusterResult, String;
    /// `cmd_github_pr_plan_dry_run`
    fn plan(repo: &str, request: &PlanRequest) -> PrDryRunPlan, String;
    /// `cmd_github_pr_execute_plan`
    fn execute_plan(repo: &str, run: &PlanRun, repository: &str) -> PrExecuteResult, String;

    /// `cmd_github_run_failed_jobs`
    fn run_failed_jobs(repo: &str, run_id: u64) -> FailedRunJobsReport, String;
    /// `cmd_github_trigger_workflow`
    fn trigger_workflow(repo: &str, workflow: &str, git_ref: &str, repository: &str) -> Guarded<String>, String;
    /// `cmd_github_rerun_run`; `mode` is "failed" or "job".
    fn rerun_run(repo: &str, run_id: u64, repository: &str, mode: Option<&str>, job_id: Option<u64>) -> Guarded<String>, String;
    /// `cmd_github_cancel_run`
    fn cancel_run(repo: &str, run_id: u64, repository: &str) -> Guarded<String>, String;
    /// `cmd_ci_local`
    fn ci_local(repo: &str) -> CiLocalReport, String;

    /// `cmd_github_create_issue`
    fn create_issue(repo: &str, title: &str, body: &str, labels: &[String], repository: &str) -> Guarded<String>, WriteError;
    /// `cmd_github_issue_texts`
    fn issue_texts(repo: &str, numbers: &[u64]) -> Vec<IssueTextInfo>, String;

    /// `cmd_workbench_register_repository`; answers the repository's id.
    fn register_repository(repo: &str) -> String, String;
    /// `cmd_workbench_request` `tasks.list`, every page of a repository's tasks.
    fn repository_tasks(repository_id: &str) -> Vec<TaskCard>, String;
    /// `cmd_workbench_request` `tasks.get`. Only `not_found` answers `false`.
    fn task_exists(id: &str) -> bool, String;
    /// `cmd_workbench_request` `tasks.put`. Without an id the host makes one.
    fn put_task(id: Option<&str>, draft: &TaskDraft) -> TaskCard, String;

    /// `cmd_review_outgoing_commits`
    fn review_outgoing(repo: &str) -> CommitReviewReport, String;
    /// `cmd_list_tags`
    fn tags(repo: &str) -> TagList, String;
    /// `cmd_get_status`
    fn status(repo: &str) -> Vec<FileStatus>, String;
    /// `cmd_publish_release`
    fn publish_release(repo: &str, tag: &str, message: &str, shown: Option<&ShownFindings>, sign: Option<&SignTag>) -> Publish, String;

    /// `cmd_firebase_status`
    fn firebase_status(repo: &str) -> FirebaseStatus, String;
    /// `cmd_firebase_backends`
    fn firebase_backends(repo: &str, project_id: &str) -> Guarded<FirebaseBackendsReport>, String;
    /// `cmd_firebase_rollouts`
    fn firebase_rollouts(repo: &str, project_id: &str, backend_id: &str) -> Guarded<FirebaseRolloutsReport>, String;
    /// `cmd_firebase_create_rollout`
    fn firebase_create_rollout(repo: &str, project_id: &str, backend_id: &str, git_commit: &str) -> Guarded<RolloutCreateOutcome>, String;
    /// `cmd_get_head_id`
    fn head_id(repo: &str) -> String, String;

    /// `cmd_forge_discover`
    fn forge_discover(repo: &str) -> Option<ForgeRepoRef>, String;
    /// `cmd_forge_load_context`
    fn forge_context(forge: &ForgeRepoRef) -> GitHubContext, String;
    /// `cmd_forge_post_note`
    fn forge_post_note(repo: &str, forge: &ForgeRepoRef, number: u64, body: &str) -> Guarded<ForgeNoteReceipt>, String;
    /// `cmd_tracker_import_linear`
    fn import_linear(team_key: Option<&str>, limit: u32) -> Vec<WorkbenchImportedTask>, String;
    /// `cmd_tracker_import_jira`
    fn import_jira(site: &str, jql: &str, email: Option<&str>, limit: u32) -> Vec<WorkbenchImportedTask>, String;

    /// The model that would answer now: what `harnessStore.aiReadiness` works
    /// out from `cmd_harness_status`, `cmd_get_tool_config` and the local model.
    fn ai_readiness() -> AiReadiness, String;
    /// `cmd_ai_review`. `confirmed_model` is the cloud model a person agreed to.
    fn ai_review(repo: &str, target: &ReviewTarget, confirmed_model: Option<&str>) -> AiReview, String;
    /// `manvi_pr_review` of `cmd_get_tool_config`: whether the review is on.
    fn manvi_review_enabled() -> bool, String;
    /// `cmd_github_manvi_review`
    fn manvi_review(repo: &str, number: u64, head_oid: &str, confirmed: &ManviReviewTarget) -> ManviReview, String;

    /// `cmd_get_file_blob` of the file on disk.
    fn file_blob(repo: &str, path: &str) -> FileBlob, String;
    /// `cmd_write_file_content`, refused when the file is not `expected_base`.
    /// The text came from outside, which the host is told.
    fn write_outside_text(repo: &str, path: &str, content: &str, expected_base: &str) -> Guarded<SavedFile>, String;
}
