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

const GITHUB_RATE_PROVIDER: &str = "github";
const GITHUB_RATE_ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const BULK_MERGE_PACE_DELAY: std::time::Duration = std::time::Duration::from_millis(250);
const BULK_MERGE_MAX_CONSECUTIVE_429S: u32 = 3;

/// Per-item outcome of [`cmd_github_pr_bulk_merge`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkMergeItemOutcome {
    pub number: u64,
    pub head_oid: String,
    pub method: crate::github::PrMergeMethod,
    pub status: String,
    pub output: Option<String>,
    pub error: Option<String>,
    pub policy: Option<crate::harness::PolicyVerdict>,
}

/// Result of [`cmd_github_pr_bulk_merge`], both for `dry_run` previews and
/// rate-limited live executions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkMergeResult {
    pub dry_run: bool,
    pub method: crate::github::PrMergeMethod,
    pub delete_branch: bool,
    pub approval_id: Option<String>,
    pub items: Vec<BulkMergeItemOutcome>,
    pub aborted_due_to_rate_limit: bool,
}

/// Records a host-only `pr_mutation_approval` in the workbench store for a
/// remote PR merge, close, or bulk merge.
#[tauri::command(async)]
pub async fn cmd_github_approve_pr_mutation(
    repo_path: String,
    action_kind: String,
    targets: Vec<crate::workbench::review::PrMutationTarget>,
    note: Option<String>,
    ttl_secs: Option<u64>,
) -> Result<crate::workbench::review::PrMutationApproval, IpcError> {
    off_thread(move || {
        let state = crate::workbench::review::store();
        crate::workbench::review::record_pr_mutation_approval(
            &state,
            &repo_path,
            &action_kind,
            &targets,
            note.as_deref(),
            ttl_secs,
        )
        .map_err(|e| CommandError::from(e.message))
    })
    .await
}

fn run_governed_pr_call<F>(
    governor: &crate::workbench::rate_governor::RateGovernor,
    acquire_timeout: std::time::Duration,
    runner: F,
) -> Result<String, (CommandError, Option<std::time::Duration>)>
where
    F: FnOnce() -> Result<String, CommandError>,
{
    let _permit = governor
        .acquire_within(GITHUB_RATE_PROVIDER, acquire_timeout)
        .map_err(|wait| (CommandError::from(wait.to_string()), Some(wait.retry_after)))?;
    match runner() {
        Ok(out) => {
            governor.record_success(GITHUB_RATE_PROVIDER);
            Ok(out)
        }
        Err(err) => {
            if let Some(hint) =
                crate::workbench::rate_governor::RateGovernor::detect_rate_limit_signal(
                    err.message(),
                )
            {
                let hint_opt = (hint > std::time::Duration::ZERO).then_some(hint);
                let delay = governor.record_rate_limit(GITHUB_RATE_PROVIDER, hint_opt);
                Err((err, Some(delay)))
            } else {
                Err((err, None))
            }
        }
    }
}

fn execute_pr_action_with_runner<F>(
    repo_path: &str,
    action: &crate::github::PrAction,
    approval_id: Option<&str>,
    governor: &crate::workbench::rate_governor::RateGovernor,
    acquire_timeout: std::time::Duration,
    runner: F,
) -> Result<Guarded<String>, CommandError>
where
    F: FnOnce(&str, &[String]) -> Result<String, CommandError>,
{
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let head = match action {
        crate::github::PrAction::Create { .. } => GitReader::current_branch(repo_path)?,
        _ => None,
    };
    let (requires_approval, expected_head_oid) = match action {
        crate::github::PrAction::Merge { head_oid, .. }
        | crate::github::PrAction::Close { head_oid, .. } => (true, Some(head_oid.as_str())),
        _ => (false, None),
    };
    if requires_approval
        && approval_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .is_none()
    {
        return Err(
            "Remote PR merge or close requires a valid host approval_id from the workbench ledger"
                .into(),
        );
    }
    let argv = crate::github::pr_action_argv(&remote, action, head.as_deref())?;
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let policy = crate::harness::guard_command_with_approval(
        repo_path,
        &refs,
        approval_id,
        expected_head_oid,
    )
    .map_err(CommandError::from)?;
    let output = run_governed_pr_call(governor, acquire_timeout, || runner(repo_path, &argv))
        .map_err(|(err, _)| err)?;
    Ok(Guarded { policy, output })
}

#[allow(clippy::too_many_arguments)]
fn execute_pr_bulk_merge_with_runner<F>(
    repo_path: &str,
    items: &[crate::github::BulkMergeItem],
    method: crate::github::PrMergeMethod,
    delete_branch: bool,
    dry_run: bool,
    approval_id: Option<&str>,
    governor: &crate::workbench::rate_governor::RateGovernor,
    pace_delay: std::time::Duration,
    acquire_timeout: std::time::Duration,
    max_consecutive_429s: u32,
    mut runner: F,
) -> Result<BulkMergeResult, CommandError>
where
    F: FnMut(&str, &[String]) -> Result<String, CommandError>,
{
    if items.is_empty() {
        return Err("Bulk merge requires at least one pull request item".into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;

    // Validate every item upfront before any preview or remote write.
    let mut planned_argvs = Vec::with_capacity(items.len());
    for item in items {
        let argv = crate::github::bulk_merge_item_argv(&remote, item, method, delete_branch)?;
        planned_argvs.push((item, argv));
    }

    if dry_run {
        let preview_items = items
            .iter()
            .map(|item| BulkMergeItemOutcome {
                number: item.number,
                head_oid: item.head_oid.clone(),
                method,
                status: "dry_run".to_string(),
                output: None,
                error: None,
                policy: None,
            })
            .collect();
        return Ok(BulkMergeResult {
            dry_run: true,
            method,
            delete_branch,
            approval_id: approval_id.map(str::to_owned),
            items: preview_items,
            aborted_due_to_rate_limit: false,
        });
    }

    let approval_id = approval_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            CommandError::from(
                "Bulk merge requires a valid host approval_id from the workbench ledger",
            )
        })?;

    let mut outcomes = Vec::with_capacity(items.len());
    let mut consecutive_429s: u32 = 0;
    let mut aborted_due_to_rate_limit = false;

    for (idx, (item, argv)) in planned_argvs.iter().enumerate() {
        if aborted_due_to_rate_limit {
            outcomes.push(BulkMergeItemOutcome {
                number: item.number,
                head_oid: item.head_oid.clone(),
                method,
                status: "aborted_rate_limit".to_string(),
                output: None,
                error: Some(
                    "Aborted remaining items after repeated 429 rate-limit responses".into(),
                ),
                policy: None,
            });
            continue;
        }
        if idx > 0 && !pace_delay.is_zero() {
            std::thread::sleep(pace_delay);
        }
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = match crate::harness::guard_command_with_approval(
            repo_path,
            &refs,
            Some(approval_id),
            Some(&item.head_oid),
        ) {
            Ok(verdict) => verdict,
            Err(err) => {
                outcomes.push(BulkMergeItemOutcome {
                    number: item.number,
                    head_oid: item.head_oid.clone(),
                    method,
                    status: "blocked".to_string(),
                    output: None,
                    error: Some(err),
                    policy: None,
                });
                continue;
            }
        };

        let mut item_done = false;
        while !item_done {
            match run_governed_pr_call(governor, acquire_timeout, || runner(repo_path, argv)) {
                Ok(out) => {
                    consecutive_429s = 0;
                    outcomes.push(BulkMergeItemOutcome {
                        number: item.number,
                        head_oid: item.head_oid.clone(),
                        method,
                        status: "merged".to_string(),
                        output: Some(out),
                        error: None,
                        policy: Some(policy.clone()),
                    });
                    item_done = true;
                }
                Err((err, Some(_backoff))) => {
                    consecutive_429s = consecutive_429s.saturating_add(1);
                    if consecutive_429s >= max_consecutive_429s {
                        aborted_due_to_rate_limit = true;
                        outcomes.push(BulkMergeItemOutcome {
                            number: item.number,
                            head_oid: item.head_oid.clone(),
                            method,
                            status: "rate_limited".to_string(),
                            output: None,
                            error: Some(err.into_message()),
                            policy: Some(policy.clone()),
                        });
                        item_done = true;
                    }
                    // Otherwise retry after RateGovernor::acquire_within honors the scheduled backoff.
                }
                Err((err, None)) => {
                    consecutive_429s = 0;
                    outcomes.push(BulkMergeItemOutcome {
                        number: item.number,
                        head_oid: item.head_oid.clone(),
                        method,
                        status: "failed".to_string(),
                        output: None,
                        error: Some(err.into_message()),
                        policy: Some(policy.clone()),
                    });
                    item_done = true;
                }
            }
        }
    }

    Ok(BulkMergeResult {
        dry_run: false,
        method,
        delete_branch,
        approval_id: Some(approval_id.to_string()),
        items: outcomes,
        aborted_due_to_rate_limit,
    })
}

/// Creates, reviews, merges, or closes a pull request through gh. Merge and
/// close actions require a valid host `approval_id` bound to the PR number and
/// head OID, routed through `guard_command_with_approval` and `RateGovernor`.
#[tauri::command(async)]
pub async fn cmd_github_pr_action(
    repo_path: String,
    action: crate::github::PrAction,
    approval_id: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        execute_pr_action_with_runner(
            &repo_path,
            &action,
            approval_id.as_deref(),
            crate::workbench::rate_governor::RateGovernor::shared(),
            GITHUB_RATE_ACQUIRE_TIMEOUT,
            crate::github::run_pr_action,
        )
    })
    .await
}

/// Previews (`dry_run: true`, zero remote calls) or executes a rate-limited
/// bulk merge of pull requests, requiring a valid host `approval_id` and
/// pacing each merge through `guard_command_with_approval` and `RateGovernor`.
#[tauri::command(async)]
pub async fn cmd_github_pr_bulk_merge(
    repo_path: String,
    items: Vec<crate::github::BulkMergeItem>,
    method: crate::github::PrMergeMethod,
    delete_branch: bool,
    dry_run: bool,
    approval_id: Option<String>,
) -> Result<BulkMergeResult, IpcError> {
    off_thread(move || {
        execute_pr_bulk_merge_with_runner(
            &repo_path,
            &items,
            method,
            delete_branch,
            dry_run,
            approval_id.as_deref(),
            crate::workbench::rate_governor::RateGovernor::shared(),
            BULK_MERGE_PACE_DELAY,
            GITHUB_RATE_ACQUIRE_TIMEOUT,
            BULK_MERGE_MAX_CONSECUTIVE_429S,
            crate::github::run_pr_action,
        )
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

#[cfg(test)]
mod pr_mutation_tests {
    use super::*;
    use crate::github::{BulkMergeItem, PrAction, PrMergeMethod};
    use crate::workbench::rate_governor::{RateGovernor, RateGovernorConfig};
    use crate::workbench::review::{record_pr_mutation_approval, PrMutationTarget};
    use std::cell::Cell;
    use std::time::Duration;

    fn init_github_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::test_support::git_in(root, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(
            root,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/demo.git",
            ],
        );
        crate::test_support::trust_repo(root);
        let root_str = root.to_str().unwrap().to_string();
        (dir, root_str)
    }

    fn fast_governor() -> RateGovernor {
        RateGovernor::new(RateGovernorConfig {
            default_max_concurrent: 1,
            base_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(5),
            jitter_ratio: 0.0,
            ..RateGovernorConfig::default()
        })
    }

    #[test]
    fn bulk_merge_dry_run_performs_zero_remote_calls() {
        let (_dir, repo_path) = init_github_repo();
        let gov = fast_governor();
        let calls = Cell::new(0usize);
        let items = vec![
            BulkMergeItem {
                number: 101,
                head_oid: "aaaa1111bbbb2222cccc3333dddd4444eeee5555".to_string(),
            },
            BulkMergeItem {
                number: 102,
                head_oid: "1111aaaa2222bbbb3333cccc4444dddd5555eeee".to_string(),
            },
        ];

        let res = execute_pr_bulk_merge_with_runner(
            &repo_path,
            &items,
            PrMergeMethod::Squash,
            true,
            true,
            None,
            &gov,
            Duration::ZERO,
            Duration::from_secs(1),
            3,
            |_repo, _argv| {
                calls.set(calls.get() + 1);
                Ok("should not run".to_string())
            },
        )
        .expect("dry_run should succeed without approval or remote calls");

        assert_eq!(calls.get(), 0, "dry_run must make zero remote calls");
        assert!(res.dry_run);
        assert!(!res.aborted_due_to_rate_limit);
        assert_eq!(res.items.len(), 2);
        assert_eq!(res.items[0].number, 101);
        assert_eq!(res.items[0].status, "dry_run");
        assert_eq!(res.items[1].number, 102);
        assert_eq!(res.items[1].status, "dry_run");
    }

    #[test]
    fn pr_action_merge_and_close_require_matching_host_approval() {
        let _lock = crate::harness::sidecar::test_serial();
        let (_dir, repo_path) = init_github_repo();
        let profile_dir = tempfile::tempdir().unwrap();
        let _profile = crate::workbench::review::use_test_profile(&profile_dir.path().join("p.db"));
        let gov = fast_governor();

        let head = "aaaa1111bbbb2222cccc3333dddd4444eeee5555".to_string();
        let merge_action = PrAction::Merge {
            number: 42,
            method: PrMergeMethod::Squash,
            delete_branch: false,
            head_oid: head.clone(),
        };

        // Missing approval_id must fail before invoking runner.
        let calls = Cell::new(0usize);
        let err = execute_pr_action_with_runner(
            &repo_path,
            &merge_action,
            None,
            &gov,
            Duration::from_secs(1),
            |_repo, _argv| {
                calls.set(calls.get() + 1);
                Ok("merged".to_string())
            },
        )
        .expect_err("merge without approval_id must fail");
        assert_eq!(calls.get(), 0);
        assert!(err.message().contains("approval_id"));

        // Record a host approval for PR 42 with `head`.
        let store = crate::workbench::review::store();
        let approval = record_pr_mutation_approval(
            &store,
            &repo_path,
            "merge",
            &[PrMutationTarget {
                number: 42,
                head_oid: head.clone(),
            }],
            Some("approved in test"),
            Some(300),
        )
        .expect("record approval");

        // Stale head OID must fail closed even with a valid approval ID.
        let stale_merge = PrAction::Merge {
            number: 42,
            method: PrMergeMethod::Squash,
            delete_branch: false,
            head_oid: "ffffffffffffffffffffffffffffffffffffffff".to_string(),
        };
        let err = execute_pr_action_with_runner(
            &repo_path,
            &stale_merge,
            Some(&approval.id),
            &gov,
            Duration::from_secs(1),
            |_repo, _argv| {
                calls.set(calls.get() + 1);
                Ok("merged".to_string())
            },
        )
        .expect_err("merge with stale head OID must fail");
        assert_eq!(calls.get(), 0);
        assert!(
            err.message().contains("stale")
                || err.message().contains("head")
                || err.message().contains("pr_mutation_approval")
                || err.message().contains("approval"),
            "unexpected stale-head error: {}",
            err.message()
        );

        // Matching approval ID + head OID executes through runner.
        let ok = execute_pr_action_with_runner(
            &repo_path,
            &merge_action,
            Some(&approval.id),
            &gov,
            Duration::from_secs(1),
            |_repo, argv| {
                calls.set(calls.get() + 1);
                assert!(argv.iter().any(|a| a == "merge"));
                assert!(argv.iter().any(|a| a == "42"));
                Ok("merged #42".to_string())
            },
        )
        .expect("approved merge should succeed");
        assert_eq!(calls.get(), 1);
        assert_eq!(ok.output, "merged #42");

        // Close action with matching close approval succeeds.
        let close_approval = record_pr_mutation_approval(
            &store,
            &repo_path,
            "close",
            &[PrMutationTarget {
                number: 43,
                head_oid: head.clone(),
            }],
            None,
            Some(300),
        )
        .expect("record close approval");
        let close_action = PrAction::Close {
            number: 43,
            head_oid: head,
            comment: Some("closing".to_string()),
            delete_branch: true,
        };
        let closed = execute_pr_action_with_runner(
            &repo_path,
            &close_action,
            Some(&close_approval.id),
            &gov,
            Duration::from_secs(1),
            |_repo, argv| {
                assert!(argv.iter().any(|a| a == "close"));
                assert!(argv.iter().any(|a| a == "--delete-branch"));
                Ok("closed #43".to_string())
            },
        )
        .expect("approved close should succeed");
        assert_eq!(closed.output, "closed #43");
    }

    #[test]
    fn bulk_merge_aborts_remaining_items_after_repeated_429s() {
        let _lock = crate::harness::sidecar::test_serial();
        let (_dir, repo_path) = init_github_repo();
        let profile_dir = tempfile::tempdir().unwrap();
        let _profile = crate::workbench::review::use_test_profile(&profile_dir.path().join("p.db"));
        let gov = fast_governor();

        let items = vec![
            BulkMergeItem {
                number: 10,
                head_oid: "1010101010101010101010101010101010101010".to_string(),
            },
            BulkMergeItem {
                number: 11,
                head_oid: "1111111111111111111111111111111111111111".to_string(),
            },
            BulkMergeItem {
                number: 12,
                head_oid: "1212121212121212121212121212121212121212".to_string(),
            },
        ];
        let store = crate::workbench::review::store();
        let targets: Vec<PrMutationTarget> = items
            .iter()
            .map(|i| PrMutationTarget {
                number: i.number,
                head_oid: i.head_oid.clone(),
            })
            .collect();
        let approval = record_pr_mutation_approval(
            &store,
            &repo_path,
            "bulk_merge",
            &targets,
            Some("bulk merge test"),
            Some(300),
        )
        .expect("record bulk approval");

        let mut call_count = 0usize;
        let res = execute_pr_bulk_merge_with_runner(
            &repo_path,
            &items,
            PrMergeMethod::Squash,
            false,
            false,
            Some(&approval.id),
            &gov,
            Duration::ZERO,
            Duration::from_secs(1),
            2,
            |_repo, argv| {
                call_count += 1;
                if argv.iter().any(|a| a == "10") {
                    return Ok("merged #10".to_string());
                }
                Err(CommandError::from(
                    "HTTP 429: secondary rate limit exceeded; retry-after: 0",
                ))
            },
        )
        .expect("bulk merge returns structured result");

        assert!(res.aborted_due_to_rate_limit);
        assert_eq!(res.items.len(), 3);
        assert_eq!(res.items[0].status, "merged");
        assert_eq!(res.items[1].status, "rate_limited");
        assert_eq!(res.items[2].status, "aborted_rate_limit");
        // Item #10 ran once, item #11 retried until hitting max_consecutive_429s (2), item #12 never ran.
        assert_eq!(call_count, 3);
    }
}
