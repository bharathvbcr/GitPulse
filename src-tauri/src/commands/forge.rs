//! GitHub, Firebase and local CI commands.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_github_context(repo_path: String) -> GitHubContext {
    // `load_github_context` shells out to `gh` (up to 45s per call), so it
    // must not occupy an async worker thread. A pool failure surfaces the
    // same degraded context a missing CLI would.
    off_thread(move || Ok::<_, String>(load_github_context(&repo_path)).map_err(CommandError::from))
        .await
        .map_err(|e| e.message)
        .unwrap_or_else(|e| GitHubContext {
            available: false,
            cli_present: false,
            host: String::new(),
            owner: String::new(),
            repo: String::new(),
            html_url: String::new(),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            error: Some(e),
            issues: Vec::new(),
            issues_error: None,
            issues_truncated: false,
            releases: Vec::new(),
            releases_error: None,
            releases_truncated: false,
            warnings: Vec::new(),
        })
}

/// The workflow-run listing alone, for the live delivery poll.
///
/// One `gh` call where [`cmd_github_context`] makes four, because this one is
/// on a repeating timer while a run is in flight. Like every other report
/// here it carries its own failure rather than rejecting, and `checked:
/// false` is what stops a failed poll from rendering as "no runs".
#[tauri::command(async)]
pub async fn cmd_github_runs(repo_path: String) -> crate::github::GitHubRunsReport {
    off_thread(move || {
        Ok::<_, String>(load_workflow_runs_report(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::GitHubRunsReport {
        available: false,
        checked: false,
        cli_present: false,
        owner: String::new(),
        repo: String::new(),
        runs: Vec::new(),
        truncated: false,
        error: Some(e),
        went_red: Vec::new(),
    })
}

/// Open Dependabot alerts for the Health view, via `gh api`. Like
/// [`cmd_github_context`], the report carries its own error state instead of
/// rejecting: "could not check" must stay distinct from "no alerts".
#[tauri::command(async)]
pub async fn cmd_github_dependabot_alerts(repo_path: String) -> DependabotReport {
    off_thread(move || {
        Ok::<_, String>(load_dependabot_alerts(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(DependabotReport::transport_failure)
}

/// GitHub avatars for commit authors, resolved from commit oids via
/// `gh api graphql`. The report carries its own error state instead of
/// rejecting: "could not look up" must stay distinct from "no GitHub account".
#[tauri::command(async)]
pub async fn cmd_github_author_avatars(
    repo_path: String,
    authors: Vec<AuthorAvatarQuery>,
) -> AuthorAvatarReport {
    off_thread(move || {
        Ok::<_, String>(load_author_avatars(&repo_path, authors)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(AuthorAvatarReport::transport_failure)
}

/// Open GitHub code scanning alerts for the Health view, via `gh api`. Like
/// [`cmd_github_dependabot_alerts`], the report carries its own error state
/// instead of rejecting: "could not check" must stay distinct from "no alerts".
#[tauri::command(async)]
pub async fn cmd_github_code_scanning_alerts(repo_path: String) -> CodeScanningReport {
    off_thread(move || {
        Ok::<_, String>(load_code_scanning_alerts(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(CodeScanningReport::transport_failure)
}

#[tauri::command(async)]
pub async fn cmd_github_create_issue(
    repo_path: String,
    title: String,
    body: String,
    labels: Vec<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Validate before anything external runs, then judge the exact argv
        // create_issue executes — built once by the shared `issue_create_argv`
        // builder (program name included) and consumed by both the gate and
        // the executor, so the judged line can never drift from the run one.
        validate_issue_payload(&title, &body, &labels)?;
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = issue_create_argv(&remote, &title, IssueBody::Inline(&body), &labels);
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = create_issue(&repo_path, &remote, &title, &body, &labels)?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_github_checkout_pr(
    repo_path: String,
    number: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // pr_checkout_argv refuses a fabricated number before discovery, so
        // an invalid request never produces a judged-but-unexecutable line.
        // One remote discovery feeds both the gate and the executor: the
        // `--repo` the gate approved is exactly the one gh is pinned to.
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = pr_checkout_argv(&remote, number)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = checkout_pull_request(&repo_path, &remote, number)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Opens pull request `number` in a new linked worktree. The main checkout is
/// not switched. `cow_caches` and `run_hooks` are the same options
/// [`cmd_add_worktree`] takes; the argv is built in `github::pr_worktree` and
/// `engine::worktree`, and every line is judged before it runs.
#[tauri::command(async)]
pub async fn cmd_github_open_pr_worktree(
    repo_path: String,
    number: u64,
    cow_caches: bool,
    run_hooks: bool,
) -> Result<Guarded<crate::github::pr_worktree::PrWorktreeOpened>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |repo: &str, argv: &[&str]| -> Result<(), String> {
            let verdict = guard(repo, argv)?;
            fold.record(verdict);
            Ok(())
        };
        let opened = crate::github::pr_worktree::open_pull_request_worktree(
            &repo_path, number, cow_caches, run_hooks, &gate,
        )?;
        let policy = fold
            .finish()
            .ok_or_else(|| CommandError::plain("Opening the pull request judged no command."))?;
        Ok(Guarded {
            policy,
            output: opened,
        })
    })
    .await
}

/// One pull request in detail (`gh pr view`). Read-only and ungated, like the
/// listings in [`cmd_github_context`].
#[tauri::command(async)]
pub async fn cmd_github_pr_view(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestDetail, IpcError> {
    off_thread(move || crate::github::view_pull_request(&repo_path, number)).await
}

#[tauri::command(async)]
pub async fn cmd_github_pr_diff(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_diff(&repo_path, number)).await
}

/// Creates, reviews or merges a pull request through gh. Each is published
/// on GitHub, so the frontend confirms first. The argv is built once, judged,
/// and that same argv is what runs.
#[tauri::command(async)]
pub async fn cmd_github_pr_action(
    repo_path: String,
    action: crate::github::PrAction,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let head = match action {
            crate::github::PrAction::Create { .. } => GitReader::current_branch(&repo_path)?,
            _ => None,
        };
        let argv = crate::github::pr_action_argv(&remote, &action, head.as_deref())?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_action(&repo_path, &argv)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// The repository's Actions workflows (`gh workflow list`). A separate,
/// lazily-loaded command rather than another section of
/// [`cmd_github_context`]: that call already serializes four gh round trips,
/// and the workflows list is only needed on its own panel.
#[tauri::command(async)]
pub async fn cmd_github_workflows(repo_path: String) -> crate::github::actions::WorkflowsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::actions::load_workflows_report(&repo_path))
            .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::actions::WorkflowsReport::unavailable(false, Some(e)))
}

/// Dispatches a workflow (`gh workflow run <selector> --ref <ref>`), after
/// the command gate has judged the exact line. The selector is the workflow's
/// file path from the listing; only dispatchable workflows succeed upstream.
#[tauri::command(async)]
pub async fn cmd_github_trigger_workflow(
    repo_path: String,
    workflow: String,
    git_ref: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned =
            crate::github::actions::trigger_workflow_argv(&remote, &workflow, &git_ref)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output =
            crate::github::actions::trigger_workflow(&repo_path, &remote, &workflow, &git_ref)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Re-runs a workflow run (`gh run rerun <id>`), gated like every action.
#[tauri::command(async)]
pub async fn cmd_github_rerun_run(
    repo_path: String,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = crate::github::actions::rerun_run_argv(&remote, run_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::actions::rerun_workflow_run(&repo_path, &remote, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Cancels an in-flight workflow run (`gh run cancel <id>`), gated.
#[tauri::command(async)]
pub async fn cmd_github_cancel_run(
    repo_path: String,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = crate::github::actions::cancel_run_argv(&remote, run_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::actions::cancel_workflow_run(&repo_path, &remote, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Returns the capability matrix for a given forge (`git_hub`, `git_lab`, `bitbucket`).
#[tauri::command]
pub fn cmd_forge_capabilities(
    kind: crate::github::forge::ForgeKind,
) -> crate::github::forge::ForgeCapabilities {
    kind.capabilities()
}

/// Unified pipeline / workflow-run listing for live polling across GitHub, GitLab, and Bitbucket.
#[tauri::command(async)]
pub async fn cmd_forge_runs(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
) -> crate::github::GitHubRunsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::forge::load_forge_runs_report(
            &repo_path, &repo,
        ))
        .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::GitHubRunsReport {
        available: false,
        checked: false,
        cli_present: true,
        owner: String::new(),
        repo: String::new(),
        runs: Vec::new(),
        truncated: false,
        error: Some(e),
        went_red: Vec::new(),
    })
}

/// Unified pull/merge request detail view across GitHub, GitLab, and Bitbucket.
#[tauri::command(async)]
pub async fn cmd_forge_pr_view(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    number: u64,
) -> Result<crate::github::PullRequestDetail, IpcError> {
    off_thread(move || {
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        provider.view_pull_request(&repo, number)
    })
    .await
}

/// Unified pull/merge request diff fetch across GitHub, GitLab, and Bitbucket.
#[tauri::command(async)]
pub async fn cmd_forge_pr_diff(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    number: u64,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    off_thread(move || {
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        provider.fetch_pull_request_diff(&repo, number)
    })
    .await
}

/// Unified pull/merge request write action (create, review, merge), gated through the write policy.
#[tauri::command(async)]
pub async fn cmd_forge_pr_action(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    action: crate::github::PrAction,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let slug = repo.slug();
        let forge_name = repo.kind.label().to_ascii_lowercase();
        let argv_owned: Vec<String> = match &action {
            crate::github::PrAction::Create { base, .. } => vec![
                forge_name,
                "pr".into(),
                "create".into(),
                "--repo".into(),
                slug,
                "--base".into(),
                base.clone(),
            ],
            crate::github::PrAction::Review {
                number, verdict, ..
            } => vec![
                forge_name,
                "pr".into(),
                "review".into(),
                number.to_string(),
                format!("{verdict:?}").to_ascii_lowercase(),
                "--repo".into(),
                slug,
            ],
            crate::github::PrAction::Merge {
                number,
                method,
                head_oid,
                ..
            } => vec![
                forge_name,
                "pr".into(),
                "merge".into(),
                number.to_string(),
                format!("{method:?}").to_ascii_lowercase(),
                "--head".into(),
                head_oid.clone(),
                "--repo".into(),
                slug,
            ],
        };
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        let output = match action {
            crate::github::PrAction::Create {
                title,
                body,
                base,
                draft,
            } => {
                let head = GitReader::current_branch(&repo_path)?.ok_or_else(|| {
                    CommandError::plain("HEAD is detached; check out a branch first")
                })?;
                provider.create_pull_request(&repo, &title, &body, &head, &base, draft)?
            }
            crate::github::PrAction::Review {
                number,
                verdict,
                body,
            } => provider.review_pull_request(&repo, number, verdict, &body)?,
            crate::github::PrAction::Merge {
                number,
                method,
                delete_branch,
                head_oid,
            } => provider.merge_pull_request(&repo, number, method, delete_branch, &head_oid)?,
        };
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified in-place checkout for a PR/MR across GitHub, GitLab, and Bitbucket.
#[tauri::command(async)]
pub async fn cmd_forge_checkout_pr(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    number: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        if repo.kind == crate::github::forge::ForgeKind::GitHub {
            let remote = discover_github_remote(&repo_path)?
                .ok_or_else(|| "No GitHub remote configured".to_string())?;
            let argv_owned = pr_checkout_argv(&remote, number)?;
            let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
            let policy = guard(&repo_path, &refs)?;
            let output = checkout_pull_request(&repo_path, &remote, number)?;
            return Ok(Guarded { policy, output });
        }
        let fold = VerdictFold::default();
        let gate = |r: &str, argv: &[&str]| -> Result<(), String> {
            let verdict = guard(r, argv)?;
            fold.record(verdict);
            Ok(())
        };
        let output =
            crate::github::forge::git_ops::checkout_forge_pr(&repo_path, &repo, number, &gate)?;
        let policy = fold
            .finish()
            .ok_or_else(|| CommandError::plain("Checking out the PR/MR judged no command."))?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified linked worktree opener for a PR/MR across GitHub, GitLab, and Bitbucket.
#[tauri::command(async)]
pub async fn cmd_forge_open_pr_worktree(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    number: u64,
    cow_caches: bool,
    run_hooks: bool,
) -> Result<Guarded<crate::github::pr_worktree::PrWorktreeOpened>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |r: &str, argv: &[&str]| -> Result<(), String> {
            let verdict = guard(r, argv)?;
            fold.record(verdict);
            Ok(())
        };
        let opened = if repo.kind == crate::github::forge::ForgeKind::GitHub {
            crate::github::pr_worktree::open_pull_request_worktree(
                &repo_path, number, cow_caches, run_hooks, &gate,
            )
            .map_err(CommandError::from)?
        } else {
            crate::github::forge::git_ops::open_forge_pr_worktree(
                &repo_path, &repo, number, cow_caches, run_hooks, &gate,
            )?
        };
        let policy = fold
            .finish()
            .ok_or_else(|| CommandError::plain("Opening the PR/MR worktree judged no command."))?;
        Ok(Guarded {
            policy,
            output: opened,
        })
    })
    .await
}

/// Unified issue creation across GitHub, GitLab, and Bitbucket, gated through the write policy.
#[tauri::command(async)]
pub async fn cmd_forge_create_issue(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    title: String,
    body: String,
    labels: Vec<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        validate_issue_payload(&title, &body, &labels)?;
        let argv_owned = vec![
            repo.kind.label().to_ascii_lowercase(),
            "issue".into(),
            "create".into(),
            "--repo".into(),
            repo.slug(),
            "--title".into(),
            title.trim().to_string(),
        ];
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        let output = provider.create_issue(&repo, &title, &body, &labels)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified pipeline trigger across GitHub, GitLab, and Bitbucket, gated through the write policy.
#[tauri::command(async)]
pub async fn cmd_forge_trigger_pipeline(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    git_ref: String,
    workflow: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let argv_owned = vec![
            repo.kind.label().to_ascii_lowercase(),
            "pipeline".into(),
            "trigger".into(),
            "--repo".into(),
            repo.slug(),
            "--ref".into(),
            git_ref.trim().to_string(),
        ];
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        let output = provider.trigger_pipeline(&repo, &git_ref, workflow.as_deref())?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified pipeline rerun across GitHub, GitLab, and Bitbucket, gated through the write policy.
#[tauri::command(async)]
pub async fn cmd_forge_rerun_pipeline(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let argv_owned = vec![
            repo.kind.label().to_ascii_lowercase(),
            "pipeline".into(),
            "rerun".into(),
            run_id.to_string(),
            "--repo".into(),
            repo.slug(),
        ];
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        let output = provider.rerun_pipeline(&repo, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified pipeline cancel across GitHub, GitLab, and Bitbucket, gated through the write policy.
#[tauri::command(async)]
pub async fn cmd_forge_cancel_pipeline(
    repo_path: String,
    repo: crate::github::forge::ForgeRepoRef,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let argv_owned = vec![
            repo.kind.label().to_ascii_lowercase(),
            "pipeline".into(),
            "cancel".into(),
            run_id.to_string(),
            "--repo".into(),
            repo.slug(),
        ];
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let provider = crate::github::forge::provider_for(repo.kind, Some(&repo_path));
        let output = provider.cancel_pipeline(&repo, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// What the working tree says about this repository's Firebase setup.
///
/// Reads `.firebaserc` and `firebase.json` plus a bounded `firebase --version`
/// probe. No network, no credential, no possible mutation — so unlike the
/// listings below it is free to run on panel mount, and it returns a report
/// rather than a `Result`: "this repository does not use Firebase" is an
/// answer, not a failure.
#[tauri::command(async)]
pub async fn cmd_firebase_status(repo_path: String) -> crate::firebase::FirebaseStatus {
    off_thread(move || {
        Ok::<_, String>(crate::firebase::discover_firebase_projects(&repo_path))
            .map_err(CommandError::from)
    })
    .await
    // A thread-pool failure is not "no Firebase config": it is a status that
    // could not be read, and it says so rather than rendering as a repository
    // that does not use Firebase.
    .map_err(|e| e.message)
    .unwrap_or_else(crate::firebase::FirebaseStatus::unreadable)
}

/// Lists App Hosting backends for one project.
///
/// Returns `Guarded` because this read can mutate: upstream runs
/// `ensureApiEnabled` before the listing, which enables the App Hosting API on
/// the user's Cloud project when it is off. In this codebase `Guarded<T>` *is*
/// the declaration that a command mutates, and `command-policy-contract`
/// enforces that anything wearing it calls the write gate — so the type is the
/// honest one even though the verb reads like a query.
#[tauri::command(async)]
pub async fn cmd_firebase_backends(
    repo_path: String,
    project_id: String,
) -> Result<Guarded<crate::firebase::apphosting::FirebaseBackendsReport>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::backends_list_argv(&project_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::load_backends_report(
            &repo_path,
            &project_id,
            &argv_owned,
            probe.present,
        );
        Ok(Guarded { policy, output })
    })
    .await
}

/// Lists rollouts for one App Hosting backend, joined to local commits.
///
/// Gated for the same reason as [`cmd_firebase_backends`].
#[tauri::command(async)]
pub async fn cmd_firebase_rollouts(
    repo_path: String,
    project_id: String,
    backend_id: String,
) -> Result<Guarded<crate::firebase::apphosting::FirebaseRolloutsReport>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::rollouts_list_argv(&project_id, &backend_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::load_rollouts_report(
            &repo_path,
            &project_id,
            &backend_id,
            &argv_owned,
            probe.present,
        );
        Ok(Guarded { policy, output })
    })
    .await
}

/// Creates an App Hosting rollout pinned to one commit.
///
/// ## Security impact
///
/// This is the only command in the Firebase module that changes what the
/// user's production traffic serves, and it is not reversible by this app:
/// App Hosting publishes no rollback verb, so undoing a rollout means creating
/// another one against an earlier commit. It is also **not idempotent** —
/// upstream allocates the next rollout id per call — so calling it twice
/// deploys twice.
///
/// The containment is the same as every other action here, in the same order
/// `cmd_publish_release` establishes: validate every input before it can reach
/// argv, resolve nothing implicitly, build the argv through the *single*
/// builder that also names the program, hand that exact line to the write gate,
/// and only then execute the very bytes the gate judged. A refused verdict
/// returns `Err` before any process is spawned.
///
/// What it does **not** do: hold a credential (the user's `firebase` login
/// owns that), accept an abbreviated SHA (an ambiguous target for something
/// that reaches production), or pass `--force`. Upstream prompts only when
/// neither a branch nor a commit was named, and this always names a commit —
/// so nothing here suppresses a confirmation the user would otherwise see.
#[tauri::command(async)]
pub async fn cmd_firebase_create_rollout(
    repo_path: String,
    project_id: String,
    backend_id: String,
    git_commit: String,
) -> Result<Guarded<crate::firebase::apphosting::RolloutCreateOutcome>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::rollout_create_argv(
            &project_id,
            &backend_id,
            &git_commit,
        )?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        // Gate first, spawn second. `?` here is what keeps a refusal from
        // reaching production: nothing below runs on a blocked verdict.
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::create_rollout(
            &repo_path,
            &project_id,
            &backend_id,
            &git_commit,
            &argv_owned,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// CI:local — runs the repository's CI pipeline on this machine.
///
/// Every step is judged by the harness command gate and reaches the ledger
/// with its verdict; a completed run against a clean tree is recorded as a
/// git-native verification note on HEAD. See `ci_local` for both.
///
/// In an agent attempt's worktree the run is also the attempt's: its note names
/// the attempt's task, and the result is reported to that task as a `ci_local`
/// signal (see `workbench::ci_watch`). Failing to find the attempt is not a
/// failure of the run, so it is reported in `signal_error`, never swallowed.
#[tauri::command(async)]
pub async fn cmd_ci_local(
    workbench: State<'_, crate::workbench::WorkbenchState>,
    repo_path: String,
) -> Result<crate::ci_local::CiLocalReport, IpcError> {
    let host = workbench.inner().clone();
    off_thread(move || {
        let (attempt, lookup_error) =
            match crate::workbench::ci_watch::attempt_of(&host, &repo_path) {
                Ok(found) => (found, String::new()),
                Err(error) => (
                    None,
                    format!(
                        "the attempt for this checkout could not be looked up: {}",
                        error.message
                    ),
                ),
            };
        let mut report = crate::ci_local::run_ci_local_for(
            &repo_path,
            attempt.as_ref().map(|a| a.task_id.as_str()),
        )?;
        report.signal_error = lookup_error;
        if let (Some(attempt), Some((kind, conclusion))) =
            (attempt, crate::ci_local::attempt_signal(&report))
        {
            if let Err(error) = crate::workbench::ci_watch::record_local(
                &host,
                &attempt,
                kind,
                conclusion,
                &report.recorded_commit,
            ) {
                report.signal_error =
                    format!("the task was not told of this result: {}", error.message);
            }
        }
        Ok::<_, CommandError>(report)
    })
    .await
}
