// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A repository that exists only in memory, for tests and examples. It keeps
//! the rules the views depend on and writes down what it was asked to do.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use super::Backend;
use crate::wire::*;

#[derive(Default)]
pub struct MemoryState {
    pub statuses: Vec<FileStatus>,
    pub branches: Vec<BranchInfo>,
    /// The branches of other repositories, by path.
    pub elsewhere: BTreeMap<String, Vec<BranchInfo>>,
    pub stats: BranchStatsReport,
    pub tags: TagList,
    pub signature: CommitSignatureCheck,
    pub operation: Option<RepoOperation>,
    pub github: GitHubContext,
    pub remotes: RemoteList,
    pub stash: StashList,
    pub backups: StashBackups,
    pub stale: DeadbranchScanResult,
    pub branch_backups: Vec<DeadbranchBackupInfo>,
    pub trust: TrustPreview,
    pub identity: GitIdentity,
    pub preflight: GitPreflight,
    pub template: Option<String>,
    pub generation: AiGeneration,
    pub preview: PreviewOutcome,
    pub left: Vec<LeftFile>,
    pub prune_tags: PruneTagsPreview,
    /// Why a push has to be asked about.
    pub push_needs_asking: Option<String>,
    pub is_bare: bool,
    /// Every change that was asked for, in order.
    pub calls: Vec<String>,
    /// Methods that fail, and with what words.
    pub failures: BTreeMap<&'static str, String>,
    /// Methods that are refused once.
    pub refusals: BTreeMap<&'static str, Refusal>,
}

#[derive(Default)]
pub struct MemoryBackend(Mutex<MemoryState>);

type Answer<T> = Result<Guarded<T>, String>;
type Asked<T> = Result<Outcome<T>, String>;

impl MemoryBackend {
    pub fn new(state: MemoryState) -> Self {
        Self(Mutex::new(state))
    }

    pub fn state(&self) -> MutexGuard<'_, MemoryState> {
        self.0.lock().unwrap_or_else(|broken| broken.into_inner())
    }

    /// What was asked for since the last time.
    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut self.state().calls)
    }

    fn read<T>(
        &self,
        name: &'static str,
        read: impl FnOnce(&mut MemoryState) -> T,
    ) -> Result<T, String> {
        let mut state = self.state();
        match state.failures.get(name) {
            Some(why) => Err(why.clone()),
            None => Ok(read(&mut state)),
        }
    }

    fn change<T>(
        &self,
        name: &'static str,
        call: String,
        change: impl FnOnce(&mut MemoryState) -> Result<T, String>,
    ) -> Answer<T> {
        self.read(name, |state| {
            state
                .calls
                .push(format!("{name} {call}").trim().to_string());
            change(state)
        })?
        .map(Guarded::allowed)
    }

    fn asked<T>(
        &self,
        name: &'static str,
        call: String,
        change: impl FnOnce(&mut MemoryState) -> Result<T, String>,
    ) -> Asked<T> {
        let refusal = self.state().refusals.remove(name);
        if let Some(refusal) = refusal {
            self.state().calls.push(format!("{name} refused"));
            return Ok(Outcome::Refused(refusal));
        }
        self.change(name, call, change)
            .map(|done| Outcome::Done(Box::new(done)))
    }
}

fn find<'a>(branches: &'a mut [BranchInfo], name: &str) -> Result<&'a mut BranchInfo, String> {
    branches
        .iter_mut()
        .find(|branch| {
            let space = if branch.is_remote { "remotes" } else { "heads" };
            branch.name == name || format!("refs/{space}/{}", branch.name) == name
        })
        .ok_or_else(|| format!("branch '{name}' not found"))
}

fn or_dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

impl Backend for MemoryBackend {
    fn resolve_repo(&self, repo: &str) -> Result<ResolvedRepo, String> {
        self.read("resolve_repo", |state| ResolvedRepo {
            path: repo.into(),
            name: repo.rsplit('/').next().unwrap_or(repo).into(),
            is_bare: state.is_bare,
            common_dir: None,
        })
    }

    fn repository_trust(&self, _: &str) -> Result<TrustPreview, String> {
        self.read("repository_trust", |state| state.trust.clone())
    }

    fn grant_repository_trust(&self, _: &str, identity: &str) -> Result<(), String> {
        self.read("grant_repository_trust", |state| {
            state
                .calls
                .push(format!("grant_repository_trust {identity}"));
            state.trust.scope = TrustScope::Repository;
        })
    }

    fn status(&self, _: &str) -> Result<Vec<FileStatus>, String> {
        self.read("status", |state| state.statuses.clone())
    }

    fn branches(&self, repo: &str) -> Result<Vec<BranchInfo>, String> {
        self.read("branches", |state| {
            let other = state.elsewhere.get(repo);
            other.unwrap_or(&state.branches).clone()
        })
    }

    fn branch_stats(&self, _: &str) -> Result<BranchStatsReport, String> {
        self.read("branch_stats", |state| state.stats.clone())
    }

    fn tags(&self, _: &str) -> Result<TagList, String> {
        self.read("tags", |state| state.tags.clone())
    }

    fn verify_tag_signature(&self, _: &str, _: &str) -> Result<CommitSignatureCheck, String> {
        self.read("verify_tag_signature", |state| state.signature.clone())
    }

    fn file_content(&self, _: &str, file: &str) -> Result<String, String> {
        self.read("file_content", |_| format!("contents of {file}"))
    }

    fn repo_operation(&self, _: &str) -> Result<Option<RepoOperation>, String> {
        self.read("repo_operation", |state| state.operation.clone())
    }

    fn github_context(&self, _: &str) -> Result<GitHubContext, String> {
        self.read("github_context", |state| state.github.clone())
    }

    fn stage_file(&self, _: &str, file: &str) -> Answer<()> {
        self.change("stage_file", file.into(), |state| {
            stage(state, &[file.to_string()], true);
            Ok(())
        })
    }

    fn unstage_file(&self, _: &str, file: &str) -> Answer<()> {
        self.change("unstage_file", file.into(), |state| {
            stage(state, &[file.to_string()], false);
            Ok(())
        })
    }

    fn change_index(&self, _: &str, files: &[String], action: IndexAction) -> Answer<usize> {
        let call = format!("{action:?} {}", files.join(" "));
        self.change("change_index", call, |state| {
            stage(state, files, action == IndexAction::Stage);
            Ok(files.len())
        })
    }

    fn preview_discard(
        &self,
        _: &str,
        new_only: bool,
        file: Option<&str>,
    ) -> Result<DiscardPlan, String> {
        self.read("preview_discard", |state| DiscardPlan {
            checkout: "/repo".into(),
            files: state
                .statuses
                .iter()
                .filter(|status| file.is_none_or(|file| status.path == file))
                .map(|status| DiscardFile {
                    path: status.path.clone(),
                    kind: if status.status_code.contains('?') {
                        DiscardKind::New
                    } else {
                        DiscardKind::Modified
                    },
                    token: format!("token-{}", status.path),
                })
                .filter(|file| !new_only || file.kind == DiscardKind::New)
                .filter(|_| state.left.is_empty())
                .collect(),
            left: state.left.clone(),
        })
    }

    fn discard_changes(&self, _: &str, file: &str) -> Answer<()> {
        self.change("discard_changes", file.into(), |state| {
            state.statuses.retain(|status| status.path != file);
            Ok(())
        })
    }

    fn discard_batch(&self, _: &str, files: &[ShownFile]) -> Answer<Discarded> {
        let shown: Vec<_> = files
            .iter()
            .map(|file| format!("{}@{}", file.path, file.token))
            .collect();
        self.change("discard_batch", shown.join(" "), |state| {
            let before = state.statuses.len();
            state
                .statuses
                .retain(|status| !files.iter().any(|file| file.path == status.path));
            push_stash(state, "Waylode discard", "d15ca4d0");
            Ok(Discarded {
                discarded: before - state.statuses.len(),
                new_files: 0,
                stash_message: "Waylode discard".into(),
                stash_oid: Some("d15ca4d0".into()),
                holds_staged: false,
                remaining: Some(Vec::new()),
            })
        })
    }

    fn add_to_gitignore(&self, _: &str, pattern: &str) -> Answer<bool> {
        self.change("add_to_gitignore", pattern.into(), |_| Ok(true))
    }

    fn commit_template(&self, _: &str) -> Result<Option<String>, String> {
        self.read("commit_template", |state| state.template.clone())
    }

    fn commit(&self, _: &str, request: &CommitRequest) -> Asked<String> {
        let call = describe_commit(request);
        self.asked("commit", call, |state| {
            state.statuses.retain(|status| !status.is_staged);
            Ok("c0ffee0".into())
        })
    }

    fn quick_commit(&self, _: &str, request: &CommitRequest) -> Asked<String> {
        let call = describe_commit(request);
        self.asked("quick_commit", call, |state| {
            state.statuses.clear();
            Ok("c0ffee0".into())
        })
    }

    fn cancel_hooks(&self, _: &str, remote: bool) -> Result<usize, String> {
        self.read("cancel_hooks", |state| {
            state.calls.push(format!("cancel_hooks remote={remote}"));
            1
        })
    }

    fn git_identity(&self, _: &str) -> Result<GitIdentity, String> {
        self.read("git_identity", |state| state.identity.clone())
    }

    fn set_git_identity(
        &self,
        _: &str,
        name: &str,
        email: &str,
        scope: IdentityScope,
    ) -> Answer<GitIdentity> {
        let call = format!("{name} <{email}> {scope:?}");
        self.change("set_git_identity", call, |state| {
            state.identity = GitIdentity {
                name: Some(name.into()),
                email: Some(email.into()),
            };
            Ok(state.identity.clone())
        })
    }

    fn generate_commit_message(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<AiGeneration, String> {
        self.read("generate_commit_message", |state| state.generation.clone())
    }

    fn suggest_branch_name(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<AiGeneration, String> {
        self.read("suggest_branch_name", |state| state.generation.clone())
    }

    fn preview_edits(
        &self,
        _: &str,
        files: &[(String, String)],
        _: Option<&str>,
    ) -> Result<PreviewOutcome, String> {
        self.read("preview_edits", |state| {
            let paths: Vec<_> = files.iter().map(|(path, _)| path.as_str()).collect();
            state
                .calls
                .push(format!("preview_edits {}", paths.join(" ")));
            state.preview.clone()
        })
    }

    fn checkout(&self, _: &str, branch: &str) -> Answer<CheckoutOutcome> {
        self.change("checkout", branch.into(), |state| {
            find(&mut state.branches, branch)?;
            for other in &mut state.branches {
                other.is_current = other.name == branch;
            }
            Ok(CheckoutOutcome { detached: false })
        })
    }

    fn checkout_detached(&self, _: &str, revision: &str) -> Answer<CheckoutOutcome> {
        self.change("checkout_detached", revision.into(), |state| {
            for branch in &mut state.branches {
                branch.is_current = false;
            }
            Ok(CheckoutOutcome { detached: true })
        })
    }

    fn create_branch(&self, _: &str, name: &str, start: Option<&str>) -> Answer<()> {
        let call = format!("{name} {}", or_dash(start));
        self.change("create_branch", call, |state| {
            if find(&mut state.branches, name).is_ok() {
                return Err(format!("a branch named '{name}' already exists"));
            }
            state.branches.push(BranchInfo {
                name: name.into(),
                tip_commit_id: start.unwrap_or("HEAD").into(),
                ..Default::default()
            });
            Ok(())
        })
    }

    fn create_orphan(&self, _: &str, name: &str) -> Answer<CheckoutOutcome> {
        self.change("create_orphan", name.into(), |_| {
            Ok(CheckoutOutcome::default())
        })
    }

    fn delete_branch(&self, _: &str, name: &str, force: bool) -> Answer<()> {
        self.change("delete_branch", format!("{name} force={force}"), |state| {
            let branch = find(&mut state.branches, name)?;
            if branch.commits_ahead_of_base > 0 && !force {
                return Err(format!("error: the branch '{name}' is not fully merged."));
            }
            state.branches.retain(|branch| branch.name != name);
            Ok(())
        })
    }

    fn rename_branch(&self, _: &str, old: &str, new: &str) -> Answer<()> {
        self.change("rename_branch", format!("{old} {new}"), |state| {
            find(&mut state.branches, old)?.name = new.into();
            Ok(())
        })
    }

    fn set_upstream(&self, _: &str, branch: &str, upstream: Option<&str>) -> Answer<()> {
        let call = format!("{branch} {}", or_dash(upstream));
        self.change("set_upstream", call, |state| {
            find(&mut state.branches, branch)?.upstream =
                upstream.map(|full| full.trim_start_matches("refs/remotes/").to_string());
            Ok(())
        })
    }

    fn force_move(&self, _: &str, branch: &str, target: &str) -> Answer<String> {
        self.change("force_move", format!("{branch} {target}"), |state| {
            let branch = find(&mut state.branches, branch)?;
            Ok(std::mem::replace(&mut branch.tip_commit_id, target.into()))
        })
    }

    fn merge_branch(&self, _: &str, branch: &str, mode: MergeMode) -> Answer<String> {
        self.change("merge_branch", format!("{branch} {mode:?}"), |state| {
            find(&mut state.branches, branch)?;
            Ok("Merge made.".into())
        })
    }

    fn deadbranch_scan(
        &self,
        _: &str,
        config: &DeadbranchConfig,
    ) -> Result<DeadbranchScanResult, String> {
        self.read("deadbranch_scan", |state| {
            state.calls.push(format!(
                "deadbranch_scan days={} merged={} squash={} remote={}",
                config.days_threshold.unwrap_or(0),
                config.merged_only == Some(true),
                config.check_squash == Some(true),
                config.include_remote == Some(true),
            ));
            state.stale.clone()
        })
    }

    fn deadbranch_clean(
        &self,
        _: &str,
        branches: &[String],
        force: bool,
        create_backup: bool,
    ) -> Answer<DeadbranchCleanResult> {
        let call = format!(
            "{} force={force} backup={create_backup}",
            branches.join(" ")
        );
        self.change("deadbranch_clean", call, |state| {
            state
                .stale
                .branches
                .retain(|branch| !branches.contains(&branch.full_ref));
            Ok(DeadbranchCleanResult {
                deleted: branches.to_vec(),
                failed: Vec::new(),
                backup_path: create_backup.then(|| "/backups/one.txt".to_string()),
                message: format!("Deleted {}", branches.len()),
            })
        })
    }

    fn deadbranch_backups(&self, _: &str) -> Result<Vec<DeadbranchBackupInfo>, String> {
        self.read("deadbranch_backups", |state| state.branch_backups.clone())
    }

    fn deadbranch_restore(
        &self,
        _: &str,
        backup: &str,
        _: Option<&[String]>,
    ) -> Answer<DeadbranchRestoreResult> {
        self.change("deadbranch_restore", backup.into(), |_| {
            Ok(DeadbranchRestoreResult {
                restored: vec!["one".into()],
                failed: Vec::new(),
                message: "Restored 1".into(),
            })
        })
    }

    fn create_tag(&self, _: &str, request: &TagRequest) -> Answer<()> {
        let call = format!(
            "{} {} message={} sign={} key={}",
            request.tag_name,
            or_dash(request.commit_id.as_deref()),
            or_dash(request.message.as_deref()),
            request.sign == Some(true),
            or_dash(request.signing_key.as_deref()),
        );
        self.change("create_tag", call, |state| {
            state.tags.tags.push(TagInfo {
                name: request.tag_name.clone(),
                ..Default::default()
            });
            Ok(())
        })
    }

    fn delete_tag(&self, _: &str, tag: &str) -> Answer<()> {
        self.change("delete_tag", tag.into(), |state| {
            state.tags.tags.retain(|known| known.name != tag);
            Ok(())
        })
    }

    fn push_tag(
        &self,
        _: &str,
        remote: &str,
        tag: &str,
        shown: Option<&ShownFindings>,
    ) -> Asked<String> {
        let call = format!("{remote} {tag} shown={}", shown.is_some());
        self.asked("push_tag", call, |_| Ok(String::new()))
    }

    fn delete_remote_tag(&self, _: &str, remote: &str, tag: &str) -> Asked<String> {
        let call = format!("{remote} {tag}");
        self.asked("delete_remote_tag", call, |_| Ok(String::new()))
    }

    fn fetch(
        &self,
        _: &str,
        remote: Option<&str>,
        options: Option<&FetchOptions>,
    ) -> Asked<String> {
        let options = options.map_or_else(String::new, |options| {
            serde_json::to_string(options).unwrap_or_default()
        });
        let call = format!("{} {options}", or_dash(remote));
        self.asked("fetch", call, |_| Ok(String::new()))
    }

    fn prune_tags_preview(&self, _: &str, remote: &str) -> Result<PruneTagsPreview, String> {
        self.read("prune_tags_preview", |state| PruneTagsPreview {
            remote: remote.into(),
            ..state.prune_tags.clone()
        })
    }

    fn pull_rebase_config(&self, _: &str) -> Result<Option<String>, String> {
        self.read("pull_rebase_config", |_| None)
    }

    fn pull(&self, _: &str, request: &PullRequest) -> Asked<String> {
        let call = format!(
            "{} {} rebase={:?} ff_only={:?} autostash={:?}",
            or_dash(request.remote.as_deref()),
            or_dash(request.branch.as_deref()),
            request.rebase,
            request.ff_only,
            request.autostash,
        );
        self.asked("pull", call, |_| Ok(String::new()))
    }

    fn push(&self, _: &str, request: &PushRequest) -> Asked<String> {
        let call = format!(
            "{} {} force={} shown={} confirmed={}",
            or_dash(request.remote.as_deref()),
            or_dash(request.branch.as_deref()),
            request.force == Some(true),
            request.shown_findings.is_some(),
            or_dash(request.confirmed.as_ref().map(|to| to.url.as_str())),
        );
        self.asked("push", call, |_| Ok(String::new()))
    }

    fn push_destination(
        &self,
        _: &str,
        _: &str,
        unconfirmed: bool,
        remote: Option<&str>,
    ) -> Result<PushDestination, String> {
        self.read("push_destination", |state| {
            match state.push_needs_asking.clone().filter(|_| unconfirmed) {
                Some(why) => Err(why),
                None => Ok(PushDestination {
                    remote: remote.unwrap_or("origin").into(),
                    url: "https://example.org/r.git".into(),
                }),
            }
        })?
    }

    fn remotes(&self, _: &str) -> Result<RemoteList, String> {
        self.read("remotes", |state| state.remotes.clone())
    }

    fn change_remote(&self, _: &str, change: &RemoteChange) -> Answer<String> {
        let call = serde_json::to_string(change).unwrap_or_default();
        self.change("change_remote", call, |state| {
            let remotes = &mut state.remotes.remotes;
            match change {
                RemoteChange::Add { name, url } => remotes.push(RemoteInfo {
                    name: name.clone(),
                    fetch_url: Some(url.clone()),
                    ..Default::default()
                }),
                RemoteChange::Remove { name } => remotes.retain(|remote| remote.name != *name),
                _ => {}
            }
            Ok(String::new())
        })
    }

    fn stash_list(&self, _: &str) -> Result<StashList, String> {
        self.read("stash_list", |state| state.stash.clone())
    }

    fn stash_show(&self, _: &str, oid: &str) -> Result<DiffPayload, String> {
        self.read("stash_show", |_| DiffPayload {
            text: format!("diff of {oid}"),
            ..Default::default()
        })
    }

    fn stash_save(
        &self,
        _: &str,
        message: Option<&str>,
        options: Option<&StashSaveOptions>,
    ) -> Answer<String> {
        let options = options.map_or_else(String::new, |options| {
            serde_json::to_string(options).unwrap_or_default()
        });
        let call = format!("{} {options}", or_dash(message));
        self.change("stash_save", call, |state| {
            state.statuses.clear();
            push_stash(state, message.unwrap_or("WIP"), "57a54ed0");
            Ok(String::new())
        })
    }

    fn stash_action(&self, _: &str, request: &StashRequest) -> Asked<String> {
        let call = format!(
            "{} {} {} index={:?} branch={}",
            request.action.word(),
            request.index,
            request.expected_oid,
            request.restore_index,
            or_dash(request.branch_name.as_deref()),
        );
        self.asked("stash_action", call, |state| {
            if request.action != StashAction::Apply {
                state
                    .stash
                    .entries
                    .retain(|entry| entry.oid != request.expected_oid);
                number(&mut state.stash.entries);
            }
            Ok(String::new())
        })
    }

    fn stash_clear(&self, _: &str, oids: &[String]) -> Answer<StashesCleared> {
        self.change("stash_clear", oids.join(" "), |state| {
            state.stash.entries.clear();
            Ok(StashesCleared {
                count: oids.len(),
                backup: "refs/gitpulse/stash-backup/1-a".into(),
            })
        })
    }

    fn stash_backups(&self, _: &str) -> Result<StashBackups, String> {
        self.read("stash_backups", |state| state.backups.clone())
    }

    fn stash_bring_back(&self, _: &str, reference: &str) -> Answer<StashesBroughtBack> {
        self.change("stash_bring_back", reference.into(), |_| {
            Ok(StashesBroughtBack { count: 1 })
        })
    }

    fn git_preflight(&self) -> Result<GitPreflight, String> {
        self.read("git_preflight", |state| state.preflight.clone())
    }

    fn cancel_preview(&self, _: &str) -> Result<bool, String> {
        self.read("cancel_preview", |_| true)
    }
}

fn stage(state: &mut MemoryState, files: &[String], staged: bool) {
    for status in &mut state.statuses {
        if files.contains(&status.path) {
            status.is_staged = staged;
            status.status_code = if staged { "M " } else { " M" }.into();
        }
    }
}

fn number(entries: &mut [StashEntry]) {
    for (at, entry) in entries.iter_mut().enumerate() {
        entry.index = at;
        entry.selector = format!("stash@{{{at}}}");
    }
}

fn push_stash(state: &mut MemoryState, message: &str, oid: &str) {
    let entry = StashEntry {
        oid: oid.into(),
        message: message.into(),
        ..Default::default()
    };
    state.stash.entries.insert(0, entry);
    number(&mut state.stash.entries);
}

fn describe_commit(request: &CommitRequest) -> String {
    let session = request.session_context.as_ref();
    format!(
        "{:?} amend={} no_verify={:?} signoff={:?} sign={:?} session={} fixup={} squash={} shown={}",
        request.message,
        request.amend,
        request.no_verify,
        request.signoff,
        request.sign,
        or_dash(session.map(|session| session.session_id.as_str())),
        or_dash(request.fixup_target.as_deref()),
        or_dash(request.squash_target.as_deref()),
        request.shown_findings.is_some(),
    )
}
