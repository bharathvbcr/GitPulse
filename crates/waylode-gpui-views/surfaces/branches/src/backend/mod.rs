// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What these views ask of the host.

use crate::wire::*;

mod memory;
pub use memory::{MemoryBackend, MemoryState};

/// One method for each command. They block, so views call them off the main
/// thread. `repo` is the absolute path of the checkout.
pub trait Backend: Send + Sync {
    /// `cmd_resolve_repo`.
    fn resolve_repo(&self, repo: &str) -> Result<ResolvedRepo, String>;
    /// `cmd_repository_trust`.
    fn repository_trust(&self, repo: &str) -> Result<TrustPreview, String>;
    /// `cmd_grant_repository_trust`. The host asks in a window of its own, which
    /// no view can answer. An error when the person says no.
    fn grant_repository_trust(&self, repo: &str, expected_identity: &str) -> Result<(), String>;
    /// `cmd_get_status`, with `skip_if_unchanged: None`.
    fn status(&self, repo: &str) -> Result<Vec<FileStatus>, String>;
    /// `cmd_list_branches`.
    fn branches(&self, repo: &str) -> Result<Vec<BranchInfo>, String>;
    /// `cmd_branch_stats`.
    fn branch_stats(&self, repo: &str) -> Result<BranchStatsReport, String>;
    /// `cmd_list_tags`.
    fn tags(&self, repo: &str) -> Result<TagList, String>;
    /// `cmd_verify_tag_signature`.
    fn verify_tag_signature(&self, repo: &str, tag: &str) -> Result<CommitSignatureCheck, String>;
    /// `cmd_get_file_content` of the working tree: `commit_id: None, from_index: None`.
    fn file_content(&self, repo: &str, file: &str) -> Result<String, String>;
    /// `cmd_repo_operation`.
    fn repo_operation(&self, repo: &str) -> Result<Option<RepoOperation>, String>;
    /// `cmd_github_context`.
    fn github_context(&self, repo: &str) -> Result<GitHubContext, String>;
    /// `cmd_stage_file`.
    fn stage_file(&self, repo: &str, file: &str) -> Result<Guarded<()>, String>;
    /// `cmd_unstage_file`.
    fn unstage_file(&self, repo: &str, file: &str) -> Result<Guarded<()>, String>;
    /// `cmd_change_index`.
    fn change_index(
        &self,
        repo: &str,
        files: &[String],
        action: IndexAction,
    ) -> Result<Guarded<usize>, String>;
    /// `cmd_preview_discard`.
    fn preview_discard(
        &self,
        repo: &str,
        new_only: bool,
        file: Option<&str>,
    ) -> Result<DiscardPlan, String>;
    /// `cmd_discard_changes`. Nothing is saved first.
    fn discard_changes(&self, repo: &str, file: &str) -> Result<Guarded<()>, String>;
    /// `cmd_discard_changes_batch`.
    fn discard_batch(&self, repo: &str, files: &[ShownFile]) -> Result<Guarded<Discarded>, String>;
    /// `cmd_add_to_gitignore`. `false` when the line was there.
    fn add_to_gitignore(&self, repo: &str, pattern: &str) -> Result<Guarded<bool>, String>;
    /// `cmd_commit_template`.
    fn commit_template(&self, repo: &str) -> Result<Option<String>, String>;
    /// `cmd_commit`.
    fn commit(&self, repo: &str, request: &CommitRequest) -> Result<Outcome<String>, String>;
    /// `cmd_quick_commit`, which has no amend and no target.
    fn quick_commit(&self, repo: &str, request: &CommitRequest) -> Result<Outcome<String>, String>;
    /// `cmd_cancel_git_hooks`: stops hooks, or with `remote` a fetch, pull or push.
    /// Answers how many it stopped.
    fn cancel_hooks(&self, repo: &str, remote: bool) -> Result<usize, String>;
    /// `cmd_git_identity`.
    fn git_identity(&self, repo: &str) -> Result<GitIdentity, String>;
    /// `cmd_set_git_identity`.
    fn set_git_identity(
        &self,
        repo: &str,
        name: &str,
        email: &str,
        scope: IdentityScope,
    ) -> Result<Guarded<GitIdentity>, String>;
    /// `cmd_ai_generate_commit_message`.
    fn generate_commit_message(
        &self,
        repo: &str,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiGeneration, String>;
    /// `cmd_ai_suggest_branch_name`.
    fn suggest_branch_name(
        &self,
        repo: &str,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiGeneration, String>;
    /// `cmd_devmap_preview_many`.
    fn preview_edits(
        &self,
        repo: &str,
        files: &[(String, String)],
        cancel_token: Option<&str>,
    ) -> Result<PreviewOutcome, String>;
    /// `cmd_checkout_branch`.
    fn checkout(&self, repo: &str, branch: &str) -> Result<Guarded<CheckoutOutcome>, String>;
    /// `cmd_checkout_detached`.
    fn checkout_detached(
        &self,
        repo: &str,
        revision: &str,
    ) -> Result<Guarded<CheckoutOutcome>, String>;
    /// `cmd_create_branch`.
    fn create_branch(
        &self,
        repo: &str,
        name: &str,
        start_point: Option<&str>,
    ) -> Result<Guarded<()>, String>;
    /// `cmd_create_orphan_branch`.
    fn create_orphan(&self, repo: &str, name: &str) -> Result<Guarded<CheckoutOutcome>, String>;
    /// `cmd_delete_branch`.
    fn delete_branch(&self, repo: &str, name: &str, force: bool) -> Result<Guarded<()>, String>;
    /// `cmd_rename_branch`.
    fn rename_branch(&self, repo: &str, old: &str, new: &str) -> Result<Guarded<()>, String>;
    /// `cmd_set_upstream`.
    fn set_upstream(
        &self,
        repo: &str,
        branch: &str,
        upstream: Option<&str>,
    ) -> Result<Guarded<()>, String>;
    /// `cmd_force_move_branch`. Answers the commit it pointed at before.
    fn force_move(&self, repo: &str, branch: &str, target: &str)
        -> Result<Guarded<String>, String>;
    /// `cmd_merge_branch`.
    fn merge_branch(
        &self,
        repo: &str,
        branch: &str,
        mode: MergeMode,
    ) -> Result<Guarded<String>, String>;
    /// `cmd_deadbranch_scan`.
    fn deadbranch_scan(
        &self,
        repo: &str,
        config: &DeadbranchConfig,
    ) -> Result<DeadbranchScanResult, String>;
    /// `cmd_deadbranch_clean`.
    fn deadbranch_clean(
        &self,
        repo: &str,
        branches: &[String],
        force: bool,
        create_backup: bool,
    ) -> Result<Guarded<DeadbranchCleanResult>, String>;
    /// `cmd_deadbranch_list_backups`.
    fn deadbranch_backups(&self, repo: &str) -> Result<Vec<DeadbranchBackupInfo>, String>;
    /// `cmd_deadbranch_restore`.
    fn deadbranch_restore(
        &self,
        repo: &str,
        backup: &str,
        branches: Option<&[String]>,
    ) -> Result<Guarded<DeadbranchRestoreResult>, String>;
    /// `cmd_create_tag`.
    fn create_tag(&self, repo: &str, request: &TagRequest) -> Result<Guarded<()>, String>;
    /// `cmd_delete_tag`.
    fn delete_tag(&self, repo: &str, tag: &str) -> Result<Guarded<()>, String>;
    /// `cmd_push_tag`.
    fn push_tag(
        &self,
        repo: &str,
        remote: &str,
        tag: &str,
        shown: Option<&ShownFindings>,
    ) -> Result<Outcome<String>, String>;
    /// `cmd_delete_remote_tag`.
    fn delete_remote_tag(
        &self,
        repo: &str,
        remote: &str,
        tag: &str,
    ) -> Result<Outcome<String>, String>;
    /// `cmd_fetch`.
    fn fetch(
        &self,
        repo: &str,
        remote: Option<&str>,
        options: Option<&FetchOptions>,
    ) -> Result<Outcome<String>, String>;
    /// `cmd_fetch_prune_tags_preview`.
    fn prune_tags_preview(&self, repo: &str, remote: &str) -> Result<PruneTagsPreview, String>;
    /// `cmd_pull_rebase_config`.
    fn pull_rebase_config(&self, repo: &str) -> Result<Option<String>, String>;
    /// `cmd_pull`.
    fn pull(&self, repo: &str, request: &PullRequest) -> Result<Outcome<String>, String>;
    /// `cmd_push`.
    fn push(&self, repo: &str, request: &PushRequest) -> Result<Outcome<String>, String>;
    /// `cmd_push_destination`. With `unconfirmed` it fails when a push needs asking.
    fn push_destination(
        &self,
        repo: &str,
        branch: &str,
        unconfirmed: bool,
        remote: Option<&str>,
    ) -> Result<PushDestination, String>;
    /// `cmd_list_remotes`.
    fn remotes(&self, repo: &str) -> Result<RemoteList, String>;
    /// `cmd_remote_change`.
    fn change_remote(&self, repo: &str, change: &RemoteChange) -> Result<Guarded<String>, String>;
    /// `cmd_stash_list`.
    fn stash_list(&self, repo: &str) -> Result<StashList, String>;
    /// `cmd_stash_show`.
    fn stash_show(&self, repo: &str, oid: &str) -> Result<DiffPayload, String>;
    /// `cmd_stash_save`.
    fn stash_save(
        &self,
        repo: &str,
        message: Option<&str>,
        options: Option<&StashSaveOptions>,
    ) -> Result<Guarded<String>, String>;
    /// `cmd_stash_action`.
    fn stash_action(&self, repo: &str, request: &StashRequest) -> Result<Outcome<String>, String>;
    /// `cmd_stash_clear`.
    fn stash_clear(
        &self,
        repo: &str,
        expected_oids: &[String],
    ) -> Result<Guarded<StashesCleared>, String>;
    /// `cmd_stash_backups`.
    fn stash_backups(&self, repo: &str) -> Result<StashBackups, String>;
    /// `cmd_stash_bring_back`.
    fn stash_bring_back(
        &self,
        repo: &str,
        reference: &str,
    ) -> Result<Guarded<StashesBroughtBack>, String>;
    /// `cmd_git_preflight`.
    fn git_preflight(&self) -> Result<GitPreflight, String>;
    /// `cmd_codeintel_cancel`. Whether the query was still running.
    fn cancel_preview(&self, cancel_token: &str) -> Result<bool, String>;
}
