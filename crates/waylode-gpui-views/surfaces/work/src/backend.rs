// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What these views ask the host for, one method per command.
//!
//! Every method blocks, and a view calls it in the background. An error is the
//! host's own sentence.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{json, Value};
use waylode_gpui_views::kit::{MemoryPrefs, Prefs};

use crate::conflict::Drafts;
use crate::wire::*;

/// Writes the trait, and the same methods for [`Scripted`].
macro_rules! commands {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $kind:ty),* $(,)?) -> $out:ty;)*) => {
        // The arguments are those of the command.
        #[allow(clippy::too_many_arguments)]
        pub trait WorkBackend: Send + Sync {
            $($(#[$doc])* fn $name(&self, $($arg: $kind),*) -> Result<$out, String>;)*
        }

        impl WorkBackend for Scripted {
            $(fn $name(&self, $($arg: $kind),*) -> Result<$out, String> {
                let args = json!({ $(stringify!($arg): $arg),* });
                let answer = self.answer(stringify!($name), args)?;
                serde_json::from_value(answer)
                    .map_err(|error| format!("{}: {error}", stringify!($name)))
            })*
        }
    };
}

commands! {
    // The dashboard.
    /// `cmd_work_snapshot`
    fn work_snapshot(repo: &str, ledger_limit: Option<u32>) -> WorkSnapshot;
    /// `cmd_repo_operation`
    fn repo_operation(repo: &str) -> Option<RepoOperation>;
    /// `cmd_repo_operation_action`
    fn repo_operation_action(repo: &str, action: OperationAction) -> Guarded<String>;
    /// `cmd_terminal_run`
    fn terminal_run(repo: &str, args: &[String], timeout_secs: Option<u64>) -> TerminalRunResult;
    /// `cmd_get_status`, always with a full answer (`skip_if_unchanged: false`)
    fn status(repo: &str) -> Vec<FileStatus>;
    /// `cmd_list_branches`
    fn list_branches(repo: &str) -> Vec<BranchInfo>;
    /// `cmd_branch_cleanup_plan`
    fn branch_cleanup_plan(repo: &str) -> BranchCleanupPlan;
    /// `cmd_tag_cleanup_plan`
    fn tag_cleanup_plan(repo: &str) -> TagCleanupPlan;
    /// `cmd_delete_branch`
    fn delete_branch(repo: &str, branch_name: &str, force: bool) -> Guarded<()>;
    /// `cmd_deadbranch_clean`
    fn deadbranch_clean(repo: &str, branches: &[String], force: bool, create_backup: bool) -> Guarded<DeadbranchCleanResult>;
    /// `cmd_create_branch`; puts a deleted branch back at its old tip
    fn create_branch(repo: &str, branch_name: &str, start_point: Option<&str>) -> Guarded<()>;
    /// `cmd_ai_suggest_branch_name`
    fn suggest_branch_name(repo: &str, base_url: Option<&str>, model: Option<&str>) -> AiGeneration;
    /// `cmd_delete_tag`
    fn delete_tag(repo: &str, tag_name: &str) -> Guarded<()>;

    // Worktrees.
    /// `cmd_list_worktrees`
    fn list_worktrees(repo: &str, depth: Option<ScanDepth>) -> Vec<WorktreeInfo>;
    /// `cmd_add_worktree`; the fields of `request` are its arguments
    fn add_worktree(repo: &str, request: &AddWorktree) -> Guarded<WorktreeCreated>;
    /// `cmd_remove_worktree`
    fn remove_worktree(repo: &str, target_path: &str, force: bool) -> Result<Guarded<WorktreeRemoval>, PreRemoveHookFailed>;
    /// `cmd_lock_worktree`
    fn lock_worktree(repo: &str, target_path: &str, reason: Option<&str>) -> Guarded<()>;
    /// `cmd_unlock_worktree`
    fn unlock_worktree(repo: &str, target_path: &str) -> Guarded<()>;
    /// `cmd_move_worktree`
    fn move_worktree(repo: &str, source_path: &str, destination_path: &str) -> Guarded<Relocation>;
    /// `cmd_prune_worktree`
    fn prune_worktree(repo: &str) -> Guarded<()>;
    /// `cmd_worktree_repair_preview`
    fn worktree_repair_preview(repo: &str) -> RepairPreview;
    /// `cmd_repair_worktree`
    fn repair_worktree(repo: &str, moved: Option<&MovedByHand>, gets_git_file: &[String]) -> Guarded<Relocation>;
    /// `cmd_worktree_cow_sync`
    fn worktree_cow_sync(repo: &str, target_path: &str) -> Vec<ReflinkResult>;
    /// `cmd_worktree_merge_teardown`; the inner error is its typed one
    fn worktree_merge_teardown(
        repo: &str,
        worktree_path: &str,
        target_branch: Option<&str>,
        squash: Option<bool>,
        expected_tip: Option<&str>,
        require_write_tree: Option<bool>,
        task_id: Option<&str>,
    ) -> Result<Guarded<MergeTeardownResult>, MergeTeardownError>;
    /// `cmd_worktree_merge_batch`
    fn worktree_merge_batch(
        repo: &str,
        target_branch: Option<&str>,
        lanes: &[WorktreeMergeBatchLane],
        remove_worktrees: Option<bool>,
    ) -> WorktreeMergeBatchResult;
    /// `cmd_worktree_merge_queue_plan`
    fn worktree_merge_queue_plan(
        repo: &str,
        target_branch: Option<&str>,
        targets: &[String],
        budget_ms: Option<u64>,
    ) -> MergeQueuePlanReport;
    /// `cmd_land_queue_status`
    fn land_queue_status(repo: &str, target_branch: Option<&str>) -> LandQueueStatusSnapshot;
    /// `cmd_tool_config_get`
    fn tool_config() -> ToolConfigView;
    /// `cmd_set_auto_resolve_conflicts`
    fn set_auto_resolve_conflicts(on: bool) -> bool;
    /// `cmd_set_post_land_restack`
    fn set_post_land_restack(mode: PostLandRestackMode) -> PostLandRestackMode;
    /// `cmd_post_land_restacks`
    fn post_land_restacks(repo: &str) -> Vec<RestackRecord>;
    /// `cmd_undo_post_land_restack`
    fn undo_post_land_restack(repo: &str, id: &str) -> Guarded<RestackRecord>;
    /// `cmd_acknowledge_post_land_restack`
    fn acknowledge_post_land_restack(repo: &str, id: &str) -> ();
    /// `cmd_worktree_ai_summary`
    fn worktree_ai_summary(repo: &str, worktree_path: &str, branch: Option<&str>) -> String;
    /// `cmd_worktree_routes`
    fn worktree_routes(worktree_path: &str, branch: Option<&str>) -> Vec<WorktreeRouteInfo>;
    /// `cmd_preview_worktree_hooks`
    fn preview_worktree_hooks(repo: &str) -> Option<WorktreeHooksPreview>;
    /// `cmd_approve_worktree_hooks`
    fn approve_worktree_hooks(repo: &str, content: &str) -> ();
    /// `cmd_worktree_task`
    fn worktree_task(repo: &str, worktree_path: &str) -> Option<String>;
    /// `cmd_bind_worktree_task`
    fn bind_worktree_task(repo: &str, worktree_path: &str, task_id: &str) -> i64;
    /// `cmd_unbind_worktree_task`
    fn unbind_worktree_task(repo: &str, worktree_path: &str) -> i64;
    /// `cmd_task_view`
    fn task_view(repo: &str) -> TaskView;
    /// `cmd_task_scopes`
    fn task_scopes(repo: &str, task_ids: &[String]) -> Vec<TaskScope>;
    /// `cmd_list_submodules`
    fn list_submodules(repo: &str) -> SubmoduleList;

    /// `cmd_workbench_request` with `runs.list`, for each state that can hold a checkout.
    fn live_runs() -> Vec<LaneRun>;
    /// `cmd_workbench_request` with `repositories.list`, 200 to a page.
    fn list_repositories(cursor: Option<&str>) -> TaskPage<RegisteredRepository>;
    /// `cmd_workbench_request` with `items.list` for one repository and status, without the archive.
    fn list_tasks(repository_id: &str, status: TaskStatus, limit: usize) -> TaskPage<TaskCard>;
    /// `cmd_git_identity`
    fn git_identity(repo: &str) -> GitIdentity;
    /// Not a command: the agents of this repository as the app's agent plane holds them.
    fn agents_now(repo: &str) -> AgentsNow;
    /// Not a command: the files of this folder the app's editors hold unsaved.
    fn unsaved_files(worktree_path: &str) -> Vec<String>;
    // Branch chains and their pull requests.
    /// `cmd_get_stack_hierarchy`
    fn stack_hierarchy(repo: &str) -> StackHierarchyPayload;
    /// `cmd_restack_unavailable`
    fn restack_unavailable(repo: &str) -> Option<String>;
    /// `cmd_plan_restack`
    fn plan_restack(repo: &str, branch: &str, onto: &str, fork_point: Option<&str>, above: bool) -> Vec<StackRestackPlan>;
    /// `cmd_restack`
    fn restack(repo: &str, branch: &str, onto: &str, agreed: &AgreedRestack) -> Guarded<StackRestack>;
    /// `cmd_checkout_branch`
    fn checkout_branch(repo: &str, branch_name: &str) -> Guarded<CheckoutOutcome>;
    /// `cmd_github_context`; a failed read answers with `error` set
    fn github_context(repo: &str) -> GitHubContext;
    /// `cmd_github_write_target`
    fn github_write_target(repo: &str) -> GitHubWriteTarget;
    /// `cmd_push_destination`
    fn push_destination(repo: &str, branch: &str, unconfirmed: Option<bool>, remote: Option<&str>) -> PushDestination;
    /// `cmd_push`, without the findings of an earlier refusal
    fn push(repo: &str, remote: Option<&str>, branch: Option<&str>, force: Option<bool>, confirmed: Option<&PushDestination>) -> Guarded<String>;
    /// `cmd_github_pr_create_check`
    fn github_pr_create_check(repo: &str, action: &PrAction, repository: &str, base_is_pushed: bool) -> ();
    /// `cmd_github_pr_action`
    fn github_pr_action(repo: &str, action: &PrAction, repository: &str) -> Guarded<String>;
    /// `cmd_github_pr_view`
    fn github_pr_view(repo: &str, number: u64) -> PullRequestDetail;

    // Conflicts.
    /// `cmd_conflict_snapshot`
    fn conflict_snapshot(repo: &str, file_path: &str) -> ConflictSnapshot;
    /// `cmd_preview_conflict`
    fn preview_conflict(document: &ConflictDocument) -> String;
    /// `cmd_save_conflict`
    fn save_conflict(repo: &str, request: &ConflictSaveRequest) -> Guarded<ConflictSaveOutcome>;
    /// `cmd_auto_resolve_conflict`
    fn auto_resolve_conflict(repo: &str, file_path: &str) -> AutoResolveFilePreview;
    /// `cmd_auto_resolve_all_conflicts`
    fn auto_resolve_all_conflicts(repo: &str, request: &AutoResolveAllRequest) -> AutoResolveAllOutcome;
    /// `cmd_get_mergetool_config`
    fn mergetool_config(repo: &str) -> MergetoolConfig;
    /// `cmd_launch_mergetool`
    fn launch_mergetool(repo: &str, file_path: &str) -> Guarded<String>;
    /// `cmd_bulk_resolve_conflicts`
    fn bulk_resolve_conflicts(repo: &str, paths: &[String], side: BulkResolveSide) -> Guarded<BulkResolveConflictsOutcome>;
    /// `cmd_get_file_diff`
    fn file_diff(repo: &str, file_path: &str, is_staged: bool, ignore_whitespace: Option<bool>) -> DiffPayload;
    /// `cmd_list_conflict_proposals`
    fn list_conflict_proposals(repo: &str, branch: Option<&str>) -> ProposalListReport;
    /// `cmd_load_conflict_proposal`
    fn load_conflict_proposal(repo: &str, proposal_ref: &str) -> ProposalSessionSnapshot;
    /// `cmd_build_resolved_proposal_tree`
    fn build_resolved_proposal_tree(repo: &str, request: &BuildProposalTreeInput) -> ResolvedProposalTree;
    /// `cmd_land_resolved_proposal`
    fn land_resolved_proposal(repo: &str, request: &LandResolvedProposalInput) -> ResolvedProposalLandOutcome;

    // Races and campaigns.
    /// `cmd_best_of_n_list`
    fn best_of_n_list(repo: &str) -> Vec<BestOfNRaceView>;
    /// `cmd_best_of_n_start`
    fn best_of_n_start(repo: &str, title: &str, prompt: &str, candidates: &[BestOfNCandidateSpec], acknowledged: Option<bool>) -> BestOfNRaceView;
    /// `cmd_best_of_n_verify`
    fn best_of_n_verify(repo: &str, race_id: &str, candidate_id: &str) -> ComparisonMatrix;
    /// `cmd_best_of_n_compare`
    fn best_of_n_compare(repo: &str, race_id: &str) -> ComparisonMatrix;
    /// `cmd_best_of_n_promote`
    fn best_of_n_promote(repo: &str, race_id: &str, candidate_id: &str, require_ci_pass: Option<bool>) -> BestOfNPromoteResponse;
    /// `cmd_best_of_n_cancel`
    fn best_of_n_cancel(repo: &str, race_id: &str) -> BestOfNRaceView;
    /// `cmd_campaign_list`
    fn campaign_list(repo: &str) -> Vec<CampaignDagView>;
    /// `cmd_campaign_create`
    fn campaign_create(repo: &str, title: &str, max_parallel: usize, nodes: &[CampaignNodeSpec]) -> CampaignDagView;
    /// `cmd_campaign_start`
    fn campaign_start(repo: &str, campaign_id: &str, agreed: &AgreedCampaign, acknowledged: Option<bool>) -> CampaignDagView;
    /// `cmd_campaign_cancel`
    fn campaign_cancel(repo: &str, campaign_id: &str, node_id: Option<&str>) -> CampaignDagView;
    /// `cmd_campaign_land`
    fn campaign_land(repo: &str, campaign_id: &str) -> CampaignDagView;
    /// `cmd_campaign_export_replay`
    fn campaign_export_replay(repo: &str, campaign_id: &str, node_id: &str) -> ReplayBundleExport;
    /// `cmd_get_compare_files`
    fn compare_files(repo: &str, from: &str, to: &str, worktree_path: Option<&str>) -> CompareFiles;
    /// `cmd_get_compare_diff`
    fn compare_diff(repo: &str, from: &str, to: &str, file_path: Option<&str>, worktree_path: Option<&str>) -> DiffPayload;

    // Saved turns, and how fresh the record of a commit is.
    /// `cmd_list_turn_checkpoints`
    fn list_turn_checkpoints(repo: &str, limit: Option<usize>) -> TurnCheckpointList;
    /// `cmd_diff_turn_checkpoint`
    fn diff_turn_checkpoint(repo: &str, id: &str, against: Option<&str>) -> TurnCheckpointDiff;
    /// `cmd_restore_turn_checkpoint`
    fn restore_turn_checkpoint(repo: &str, worktree_path: Option<&str>, checkpoint_ref: &str, force: Option<bool>) -> Result<TurnCheckpointRestore, RestoreRefused>;
    /// `cmd_turn_checkpoint_settings`
    fn turn_checkpoint_settings() -> TurnCheckpointSettingsView;
    /// `cmd_turn_checkpoint_settings_save`
    fn turn_checkpoint_settings_save(enabled: bool) -> TurnCheckpointSettingsView;
    /// `cmd_provenance_freshness_batch`; one row per revision, in order
    fn provenance_freshness_batch(repo: &str, revisions: &[String], base_branch: Option<&str>) -> Vec<ProvenanceFreshness>;
}

/// What every view here is opened with.
#[derive(Clone)]
pub struct Host {
    pub backend: Arc<dyn WorkBackend>,
    pub prefs: Arc<dyn Prefs>,
    /// One for the whole app, built from the same settings.
    pub drafts: Arc<Drafts>,
    /// The repository's main folder, as the host names it.
    pub repo: String,
}

impl Host {
    /// For tests and examples.
    pub fn scripted(backend: &Arc<Scripted>, repo: &str) -> Self {
        let prefs = MemoryPrefs::shared();
        Self {
            backend: backend.clone(),
            drafts: Drafts::open(prefs.clone()),
            prefs,
            repo: repo.into(),
        }
    }
}

type Answer = Result<Value, String>;

/// A host in memory, for tests and examples: it gives the answers it was given
/// and keeps every call. A command without an answer fails, so nothing reads as
/// an empty result that nobody set.
#[derive(Default)]
pub struct Scripted(Mutex<Script>);

#[derive(Default)]
struct Script {
    answers: HashMap<&'static str, VecDeque<Answer>>,
    calls: Vec<(&'static str, Value)>,
}

impl Scripted {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn lock(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on `command` answers this.
    pub fn on(&self, command: &'static str, answer: impl Serialize) -> &Self {
        let answer = serde_json::to_value(answer).map_err(|error| error.to_string());
        self.lock().answers.insert(command, [answer].into());
        self
    }

    /// After the answers it has, `command` answers this. The last one stays.
    pub fn then(&self, command: &'static str, answer: impl Serialize) -> &Self {
        let answer = serde_json::to_value(answer).map_err(|error| error.to_string());
        let mut script = self.lock();
        script.answers.entry(command).or_default().push_back(answer);
        drop(script);
        self
    }

    pub fn fail(&self, command: &'static str, error: &str) -> &Self {
        let answer = Err(error.to_string());
        self.lock().answers.insert(command, [answer].into());
        self
    }

    fn answer(&self, command: &'static str, args: Value) -> Answer {
        let mut script = self.lock();
        script.calls.push((command, args));
        let Some(answers) = script.answers.get_mut(command) else {
            return Err(format!("This host has no answer for {command}."));
        };
        if answers.len() > 1 {
            answers.pop_front().unwrap_or(Ok(Value::Null))
        } else {
            answers.front().cloned().unwrap_or(Ok(Value::Null))
        }
    }

    /// The arguments of every call of `command` so far, oldest first.
    pub fn calls(&self, command: &str) -> Vec<Value> {
        let script = self.lock();
        let calls = script.calls.iter().filter(|(name, _)| *name == command);
        calls.map(|(_, args)| args.clone()).collect()
    }

    /// The names of all calls, in order.
    pub fn order(&self) -> Vec<&'static str> {
        self.lock().calls.iter().map(|(name, _)| *name).collect()
    }

    pub fn forget_calls(&self) {
        self.lock().calls.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_nobody_answered_fails() {
        let host = Scripted::new();
        let error = host.list_branches("/r").unwrap_err();
        assert!(error.contains("no answer for list_branches"));
        host.on("list_branches", json!([{ "name": "main" }]));
        assert_eq!(host.list_branches("/r").unwrap()[0].name, "main");
        assert_eq!(host.calls("list_branches")[1], json!({ "repo": "/r" }));
    }

    #[test]
    fn a_typed_refusal_keeps_its_type() {
        let host = Scripted::new();
        let error = MergeTeardownError::Refused {
            message: "no".into(),
        };
        let answer: Result<Guarded<MergeTeardownResult>, _> = Err(error.clone());
        host.on("worktree_merge_teardown", answer);
        let got = host.worktree_merge_teardown("/r", "/w", None, None, None, None, None);
        assert_eq!(got.unwrap().unwrap_err(), error);
    }

    #[test]
    fn answers_come_in_order_and_the_last_one_stays() {
        let host = Scripted::new();
        host.on("set_auto_resolve_conflicts", true)
            .then("set_auto_resolve_conflicts", false);
        let all: Vec<_> = (0..3)
            .map(|_| host.set_auto_resolve_conflicts(true).unwrap())
            .collect();
        assert_eq!(all, [true, false, false]);
    }
}
