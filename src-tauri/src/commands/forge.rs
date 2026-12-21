// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// Fetches diagnostic annotations for a GitHub Check Run via `gh api`.
/// Read-only and ungated, with explicit `available: false` unavailable states.
#[tauri::command(async)]
pub async fn cmd_github_pr_check_annotations(
    repo_path: String,
    check_run_id: u64,
) -> crate::github::CheckRunAnnotationsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::fetch_check_run_annotations(
            &repo_path,
            check_run_id,
        ))
        .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::CheckRunAnnotationsReport {
        available: false,
        check_run_id,
        annotations: Vec::new(),
        truncated: false,
        error: Some(e),
    })
}

/// Fetches cached, bounded Actions job logs and extracted failed step headers
/// for a GitHub Check Run via `PrCoordinator`. Read-only and ungated, with
/// explicit `available: false` unavailable states.
#[tauri::command(async)]
pub async fn cmd_github_pr_check_logs(
    repo_path: String,
    check_run_id: u64,
    head_oid: String,
) -> crate::github::CheckRunLogsReport {
    let fallback_head = head_oid.clone();
    off_thread(move || {
        Ok::<_, String>(crate::github::fetch_check_run_logs_cached(
            &repo_path,
            check_run_id,
            &head_oid,
        ))
        .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| {
        crate::github::CheckRunLogsReport::unavailable(check_run_id, fallback_head, e)
    })
}

/// Local-first pull request preflight verification: checks working-tree
/// cleanliness, `ci_local` git-native verification note, quarantined
/// `git merge-tree` dry run against base, and failing GitHub checks.
#[tauri::command(async)]
pub async fn cmd_github_pr_preflight(
    repo_path: String,
    number: Option<u64>,
    base_ref: Option<String>,
) -> Result<crate::github::pr_preflight::PrPreflightReport, IpcError> {
    off_thread(move || {
        crate::github::pr_preflight::preflight_pull_request(&repo_path, number, base_ref.as_deref())
    })
    .await
}

/// Cross-PR conflict detection and DevMap topological merge ordering across
/// open pull requests. Uses per-call staging refs and quarantined `merge-tree`.
/// When `include_dry_run_plan` is true, also syncs local PR refs and attaches
/// a hash-pinned [`crate::github::orchestrate::PrDryRunPlan`].
#[tauri::command(async)]
pub async fn cmd_github_pr_order(
    repo_path: String,
    pr_numbers: Option<Vec<u64>>,
    include_dry_run_plan: Option<bool>,
) -> Result<crate::github::pr_order::PrOrderReport, IpcError> {
    off_thread(move || {
        crate::github::pr_order::order_pull_requests_with_options(
            &repo_path,
            pr_numbers.as_deref(),
            include_dry_run_plan.unwrap_or(false),
        )
    })
    .await
}

/// Applies an approved, hash-pinned PR dry-run plan across remote pull requests.
///
/// Enforces [`crate::repository_trust::require`] before delegating to
/// [`crate::github::orchestrate::execute_plan`], which fails closed with typed
/// [`crate::github::orchestrate::PrExecutionRefusal`] codes on missing receipts,
/// mismatched plan hashes, stale pinned head SHAs, or `--admin` bypass attempts.
#[tauri::command(async)]
pub async fn cmd_github_pr_apply_plan(
    request: crate::github::orchestrate::PrExecuteRequest,
) -> Result<crate::github::orchestrate::PrExecuteResult, IpcError> {
    off_thread(move || apply_pr_plan_trusted(&request)).await
}

pub(crate) fn apply_pr_plan_trusted(
    request: &crate::github::orchestrate::PrExecuteRequest,
) -> Result<crate::github::orchestrate::PrExecuteResult, CommandError> {
    crate::repository_trust::require(std::path::Path::new(&request.repo_path))?;
    crate::github::orchestrate::execute_plan(request)
}

/// Deterministic local-first PR and worktree triage (zero network calls).
///
/// Combines local Git diff scope, cross-worktree collision risk, local cross-PR
/// stack overlap, and DevMap blast radius, optionally consulting the local `qd`
/// Unix socket when the user enabled `ask_on_pr_triage` in Lappi settings.
#[tauri::command(async)]
pub async fn cmd_lappi_pr_triage(
    repo_path: String,
    pr_number: Option<u64>,
    base_ref: Option<String>,
    head_ref: Option<String>,
    head_oid: Option<String>,
    paths: Option<Vec<String>>,
) -> Result<crate::lappi::pr_triage::PrTriageReport, IpcError> {
    off_thread(move || {
        let req = crate::lappi::pr_triage::PrTriageRequest {
            pr_number,
            base_ref: base_ref.as_deref(),
            head_ref: head_ref.as_deref(),
            head_oid: head_oid.as_deref(),
            paths: paths.as_deref(),
        };
        crate::lappi::pr_triage::triage_pr(&repo_path, &req)
    })
    .await
}

/// Budgeted local-first batch PR triage for the pull request list (zero network calls).
///
/// Inspects only locally present refs and cached metadata, capping wall-clock
/// duration and DevMap impact queries per call so the UI list never stalls.
#[tauri::command(async)]
pub async fn cmd_lappi_pr_triage_batch(
    repo_path: String,
    prs: Vec<crate::lappi::pr_triage::PrTriageBatchItemInput>,
) -> Result<crate::lappi::pr_triage::PrTriageBatchReport, IpcError> {
    off_thread(move || crate::lappi::pr_triage::triage_pr_batch(&repo_path, &prs)).await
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
        let coordinator = crate::github::PrCoordinator::for_repo(&repo_path);
        match action {
            crate::github::PrAction::Create {
                ref base,
                draft,
                override_preflight,
                ref override_reason,
                ..
            } => {
                coordinator.enforce_create_gate(
                    &repo_path,
                    base,
                    draft,
                    override_preflight,
                    override_reason.as_deref(),
                )?;
            }
            crate::github::PrAction::Merge {
                number,
                ref head_oid,
                override_preflight,
                ref override_reason,
                ..
            } => {
                coordinator.enforce_merge_gate(
                    &repo_path,
                    number,
                    head_oid,
                    override_preflight,
                    override_reason.as_deref(),
                )?;
            }
            crate::github::PrAction::Review { .. } => {}
        }
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_action(&repo_path, &argv)?;
        crate::lappi::pr_triage::record_pr_triage_outcome(&repo_path, &action);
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
mod pr_apply_plan_tests {
    use super::apply_pr_plan_trusted;
    use crate::github::orchestrate::{PrExecuteRequest, PrMergeMethod, PrRefusalCode};
    use std::collections::BTreeMap;

    #[test]
    fn cmd_github_pr_apply_plan_enforces_trust_and_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "a.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        let repo_str = repo.to_string_lossy().into_owned();

        let base_req = PrExecuteRequest {
            repo_path: repo_str.clone(),
            plan_hash: "stale-hash".to_string(),
            approval_receipt: "approved-1234".to_string(),
            approved_by: None,
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
            expected_head_shas: BTreeMap::new(),
            rate_limit_delay_ms: Some(0),
            admin: false,
        };

        // Untrusted repo fails with REPOSITORY_TRUST_REQUIRED.
        let untrusted = apply_pr_plan_trusted(&base_req)
            .expect_err("untrusted repo refused")
            .into_message();
        assert!(
            untrusted.contains("REPOSITORY_TRUST_REQUIRED"),
            "{untrusted}"
        );

        crate::test_support::trust_repo(repo);

        // Missing approval receipt fails closed with MissingApprovalReceipt.
        let missing_receipt = apply_pr_plan_trusted(&PrExecuteRequest {
            approval_receipt: String::new(),
            ..base_req.clone()
        })
        .expect("returns structured refusal");
        assert!(!missing_receipt.ok);
        assert_eq!(
            missing_receipt.refusal.as_ref().map(|r| r.code),
            Some(PrRefusalCode::MissingApprovalReceipt)
        );

        // Stale plan hash fails closed with PlanHashMismatch.
        let stale_hash =
            apply_pr_plan_trusted(&base_req).expect("returns structured refusal for stale hash");
        assert!(!stale_hash.ok);
        assert_eq!(
            stale_hash.refusal.as_ref().map(|r| r.code),
            Some(PrRefusalCode::PlanHashMismatch)
        );
    }
}
