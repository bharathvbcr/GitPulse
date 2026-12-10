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
        if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                use crate::github::forge::{
                    bitbucket::BitbucketProvider, gitlab::GitLabProvider, ForgeKind, ForgeProvider,
                };
                let forge_repo = named.repo;
                let kind_tag = forge_repo.kind.label().to_ascii_lowercase();
                let argv_owned = [
                    kind_tag,
                    "issue".to_string(),
                    "create".to_string(),
                    "--repo".to_string(),
                    forge_repo.full_path.clone(),
                    "--title".to_string(),
                    title.clone(),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = match forge_repo.kind {
                    ForgeKind::GitLab => {
                        GitLabProvider::new().create_issue(&forge_repo, &title, &body, &labels)?
                    }
                    ForgeKind::Bitbucket => BitbucketProvider::new().create_issue(
                        &forge_repo,
                        &title,
                        &body,
                        &labels,
                    )?,
                    ForgeKind::GitHub => unreachable!(),
                };
                return Ok(Guarded { policy, output });
            }
        }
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
        if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let remote_name = named.remote_name;
                let forge_repo = named.repo;
                if forge_repo.kind != crate::github::forge::ForgeKind::GitLab {
                    return Err(CommandError::plain(format!(
                        "{} does not yet support checking out pull requests directly from here",
                        forge_repo.kind.label()
                    )));
                }
                if number == 0 {
                    return Err(CommandError::plain("Merge request number must be positive"));
                }
                let repo = validate_repo(&repo_path)?;
                let head_ref =
                    crate::github::pr_worktree::forge_pr_head_ref(forge_repo.kind, number);
                let local_branch =
                    crate::github::pr_worktree::forge_pr_worktree_branch(forge_repo.kind, number);
                let fetch_argv = [
                    "git",
                    "fetch",
                    "--no-tags",
                    "--",
                    remote_name.as_str(),
                    head_ref.as_str(),
                ];
                let checkout_argv = ["git", "checkout", "-B", local_branch.as_str(), "FETCH_HEAD"];
                let fold = VerdictFold::default();
                fold.record(guard(&repo_path, &fetch_argv)?);
                fold.record(guard(&repo_path, &checkout_argv)?);
                let policy = fold.finish().ok_or_else(|| {
                    CommandError::plain("Checking out the merge request judged no command.")
                })?;
                crate::engine::process::run_command_in(
                    "git",
                    &fetch_argv[1..],
                    std::time::Duration::from_secs(90),
                    Some(&repo),
                )
                .map_err(|e| e.wrap(|msg| format!("Failed to fetch !{number}: {msg}")))?;
                crate::engine::process::run_command_in(
                    "git",
                    &checkout_argv[1..],
                    std::time::Duration::from_secs(30),
                    Some(&repo),
                )
                .map_err(|e| e.wrap(|msg| format!("Failed to check out !{number}: {msg}")))?;
                return Ok(Guarded {
                    policy,
                    output: format!("Checked out !{number} on {local_branch}"),
                });
            }
        }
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
        if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                use crate::github::forge::{
                    bitbucket::BitbucketProvider, gitlab::GitLabProvider, ForgeKind, ForgeProvider,
                };
                use crate::github::{PrAction, PrReviewVerdict};
                let forge_repo = named.repo;
                let kind_tag = forge_repo.kind.label().to_ascii_lowercase();
                let head = match &action {
                    PrAction::Create { .. } => GitReader::current_branch(&repo_path)?,
                    _ => None,
                };
                let argv_owned: Vec<String> = match &action {
                    PrAction::Create { base, .. } => vec![
                        kind_tag,
                        "mr".into(),
                        "create".into(),
                        "--repo".into(),
                        forge_repo.full_path.clone(),
                        "--base".into(),
                        base.clone(),
                        "--head".into(),
                        head.clone().unwrap_or_default(),
                    ],
                    PrAction::Review {
                        number, verdict, ..
                    } => vec![
                        kind_tag,
                        "mr".into(),
                        match verdict {
                            PrReviewVerdict::Approve => "approve",
                            PrReviewVerdict::RequestChanges => "request-changes",
                            PrReviewVerdict::Comment => "comment",
                        }
                        .into(),
                        "--repo".into(),
                        forge_repo.full_path.clone(),
                        number.to_string(),
                    ],
                    PrAction::Merge { number, .. } => vec![
                        kind_tag,
                        "mr".into(),
                        "merge".into(),
                        "--repo".into(),
                        forge_repo.full_path.clone(),
                        number.to_string(),
                    ],
                };
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = match (forge_repo.kind, action) {
                    (
                        ForgeKind::GitLab,
                        PrAction::Create {
                            title,
                            body,
                            base,
                            draft,
                        },
                    ) => {
                        let source = head.ok_or_else(|| {
                            CommandError::plain(
                                "Cannot open a merge request from a detached HEAD — switch to a branch first.",
                            )
                        })?;
                        GitLabProvider::new().create_pull_request(
                            &forge_repo,
                            &source,
                            &base,
                            &title,
                            &body,
                            draft,
                        )?
                    }
                    (
                        ForgeKind::GitLab,
                        PrAction::Review {
                            number,
                            verdict,
                            body,
                        },
                    ) => match verdict {
                        PrReviewVerdict::Approve => {
                            GitLabProvider::new().approve_pull_request(&forge_repo, number, &body)?
                        }
                        PrReviewVerdict::Comment => {
                            let receipt =
                                GitLabProvider::new().post_note(&forge_repo, number, &body)?;
                            receipt
                                .url
                                .unwrap_or_else(|| format!("Posted comment on !{number}"))
                        }
                        PrReviewVerdict::RequestChanges => {
                            let trimmed = body.trim();
                            if trimmed.is_empty() {
                                return Err(CommandError::plain(
                                    "Requesting changes on GitLab requires a comment explaining what needs to change.",
                                ));
                            }
                            let note = format!("Changes requested:\n\n{trimmed}");
                            let receipt =
                                GitLabProvider::new().post_note(&forge_repo, number, &note)?;
                            receipt
                                .url
                                .unwrap_or_else(|| format!("Posted change request comment on !{number}"))
                        }
                    },
                    (
                        ForgeKind::GitLab,
                        PrAction::Merge {
                            number,
                            method,
                            delete_branch,
                            head_oid,
                        },
                    ) => GitLabProvider::new().merge_pull_request(
                        &forge_repo,
                        number,
                        method,
                        delete_branch,
                        &head_oid,
                    )?,
                    (
                        ForgeKind::Bitbucket,
                        PrAction::Review {
                            number,
                            verdict: PrReviewVerdict::Comment,
                            body,
                        },
                    ) => {
                        let receipt =
                            BitbucketProvider::new().post_note(&forge_repo, number, &body)?;
                        receipt
                            .url
                            .unwrap_or_else(|| format!("Posted comment on #{number}"))
                    }
                    (ForgeKind::Bitbucket, _) => {
                        return Err(CommandError::plain(
                            "Bitbucket supports posting comments here; create, approve, and merge actions are not yet supported.",
                        ));
                    }
                    (ForgeKind::GitHub, _) => unreachable!(),
                };
                return Ok(Guarded { policy, output });
            }
        }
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
        if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                use crate::github::forge::{
                    bitbucket::BitbucketProvider, gitlab::GitLabProvider, ForgeKind, ForgeProvider,
                };
                let forge_repo = named.repo;
                if run_id == 0 {
                    return Err(CommandError::plain("Pipeline id must be positive"));
                }
                let kind_tag = forge_repo.kind.label().to_ascii_lowercase();
                let argv_owned = [
                    kind_tag,
                    "pipeline".to_string(),
                    "retry".to_string(),
                    "--repo".to_string(),
                    forge_repo.full_path.clone(),
                    run_id.to_string(),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = match forge_repo.kind {
                    ForgeKind::GitLab => {
                        GitLabProvider::new().retry_pipeline(&forge_repo, run_id)?
                    }
                    ForgeKind::Bitbucket => {
                        BitbucketProvider::new().retry_pipeline(&forge_repo, run_id)?
                    }
                    ForgeKind::GitHub => unreachable!(),
                };
                return Ok(Guarded { policy, output });
            }
        }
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
        if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                use crate::github::forge::{
                    bitbucket::BitbucketProvider, gitlab::GitLabProvider, ForgeKind, ForgeProvider,
                };
                let forge_repo = named.repo;
                if run_id == 0 {
                    return Err(CommandError::plain("Pipeline id must be positive"));
                }
                let kind_tag = forge_repo.kind.label().to_ascii_lowercase();
                let argv_owned = [
                    kind_tag,
                    "pipeline".to_string(),
                    "cancel".to_string(),
                    "--repo".to_string(),
                    forge_repo.full_path.clone(),
                    run_id.to_string(),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = match forge_repo.kind {
                    ForgeKind::GitLab => {
                        GitLabProvider::new().cancel_pipeline(&forge_repo, run_id)?
                    }
                    ForgeKind::Bitbucket => {
                        BitbucketProvider::new().cancel_pipeline(&forge_repo, run_id)?
                    }
                    ForgeKind::GitHub => unreachable!(),
                };
                return Ok(Guarded { policy, output });
            }
        }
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
