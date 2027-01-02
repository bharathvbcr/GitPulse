// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub, Firebase and local CI commands.

use super::policy::guard_naming_rule as guard;
use super::*;
use crate::github::pr_preflight::BaseSource;
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_github_context(repo_path: String) -> GitHubContext {
    // `load_github_context` shells out to `gh` (up to 45s per call), so it
    // must not occupy an async worker thread. A pool failure surfaces the
    // same degraded context a missing CLI would.
    off_thread(move || {
        let mut context = load_github_context(&repo_path);
        // Offered whatever the listings said: choosing the other remote is how
        // a person leaves one that cannot be read. A failed read offers nothing.
        context.remotes = crate::github::github_remote_options(&repo_path).unwrap_or_default();
        Ok::<_, CommandError>(context)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| GitHubContext {
        available: false,
        cli_present: false,
        host: String::new(),
        owner: String::new(),
        repo: String::new(),
        html_url: String::new(),
        remote_name: String::new(),
        viewer_login: None,
        pull_requests: Vec::new(),
        prs_truncated: false,
        prs_end_cursor: None,
        prs_total_count: None,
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
        remotes: Vec::new(),
        forge_kind: crate::github::forge::ForgeKind::GitHub,
        capabilities: crate::github::forge::ForgeCapabilities::github(),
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
    repository: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Validate before anything external runs, then judge the exact argv
        // create_issue executes — built once by the shared `issue_create_argv`
        // builder (program name included) and consumed by both the gate and
        // the executor, so the judged line can never drift from the run one.
        validate_issue_payload(&title, &body, &labels)?;
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
        let argv_owned = issue_create_argv(&remote, &title, IssueBody::Inline(&body), &labels);
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = create_issue(&repo_path, &remote, &title, &body, &labels)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Which repository a write from this checkout goes to, and whether that is
/// somewhere other than `origin`, so the page can say so where the person
/// clicks.
#[tauri::command(async)]
pub async fn cmd_github_write_target(
    repo_path: String,
) -> Result<crate::github::GitHubWriteTarget, IpcError> {
    off_thread(move || crate::github::github_write_target(&repo_path)).await
}

/// The text of the given issues, for adding them to the task board. Read-only
/// and ungated, like the listings in [`cmd_github_context`].
#[tauri::command(async)]
pub async fn cmd_github_issue_texts(
    repo_path: String,
    numbers: Vec<u64>,
) -> Result<Vec<crate::github::IssueTextInfo>, IpcError> {
    off_thread(move || crate::github::read_issue_texts(&repo_path, &numbers)).await
}

#[tauri::command(async)]
pub async fn cmd_github_checkout_pr(
    repo_path: String,
    number: u64,
    repository: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // pr_checkout_argv refuses a fabricated number before discovery, so
        // an invalid request never produces a judged-but-unexecutable line.
        // One remote discovery feeds both the gate and the executor: the
        // `--repo` the gate approved is exactly the one gh is pinned to.
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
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
    repository: String,
) -> Result<Guarded<crate::github::pr_worktree::PrWorktreeOpened>, IpcError> {
    off_thread(move || {
        crate::github::shown_github_remote(&repo_path, &repository)?;
        let fold = VerdictFold::default();
        let gate = |repo: &str, argv: &GateArgv<'_>| -> Result<(), String> {
            let verdict = guard_argv(repo, argv)?;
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

/// Fetches a single cursor-paginated page of pull requests by `state`,
/// optional `cursor`, and bounded `page_size` (default 50, max 50). Read-only
/// and ungated, like [`cmd_github_context`] and [`cmd_github_pr_view`].
#[tauri::command(async)]
pub async fn cmd_github_pr_page(
    repo_path: String,
    pr_state: crate::github::PrState,
    cursor: Option<String>,
    page_size: Option<usize>,
) -> Result<crate::github::PullRequestPage, IpcError> {
    off_thread(move || {
        crate::github::load_pull_request_page(&repo_path, pr_state, cursor.as_deref(), page_size)
    })
    .await
}

/// The open pull requests that ask for the signed-in person's review, in every
/// repository. Read-only and ungated, and run only when the list is opened or
/// refreshed.
#[tauri::command(async)]
pub async fn cmd_github_review_requests(
) -> Result<crate::github::inbox_sync::ReviewRequestInbox, IpcError> {
    off_thread(crate::github::inbox_sync::load_review_requests).await
}

/// Lists pull request templates in `.github/` and `docs/` for the inline PR composer.
#[tauri::command(async)]
pub async fn cmd_github_pr_templates(
    repo_path: String,
) -> Result<Vec<crate::github::PrTemplateInfo>, IpcError> {
    off_thread(move || crate::github::list_pr_templates(&repo_path)).await
}

/// Builds a deterministic PR title and body from local `base..head` commits.
#[tauri::command(async)]
pub async fn cmd_github_pr_fill_from_commits(
    repo_path: String,
    base: String,
    head: String,
) -> Result<crate::github::PrDraftSuggestion, IpcError> {
    off_thread(move || crate::github::fill_pr_draft_from_commits(&repo_path, &base, &head)).await
}

/// Cross-repository open PR inbox backed by `gh search prs` (`author:@me`,
/// `review-requested:@me`, `involves:@me`), loaded lazily on tab switch.
#[tauri::command(async)]
pub async fn cmd_github_cross_repo_inbox(
    scope: crate::github::CrossRepoInboxScope,
    limit: Option<usize>,
) -> Result<crate::github::CrossRepoPrInbox, IpcError> {
    off_thread(move || crate::github::load_cross_repo_pr_inbox(scope, limit)).await
}

/// Asks GitHub for the pull requests in `pr_state` that match `search`, when a
/// person submits one. Read-only and ungated, like [`cmd_github_pr_page`].
#[tauri::command(async)]
pub async fn cmd_github_pr_search(
    repo_path: String,
    pr_state: crate::github::PrState,
    search: String,
) -> Result<crate::github::PullRequestSearch, IpcError> {
    off_thread(move || crate::github::search_pull_requests(&repo_path, pr_state, &search)).await
}

#[tauri::command(async)]
pub async fn cmd_github_pr_diff(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_diff(&repo_path, number)).await
}

/// Has Manvi review a pull request. Sends its changes, title and description
/// to the model in `confirmed`, so it refuses without `consent`, while the
/// setting is off, and for any other model.
#[tauri::command(async)]
pub async fn cmd_github_manvi_review(
    repo_path: String,
    number: u64,
    head_oid: String,
    consent: bool,
    confirmed: crate::github::manvi_review::ManviReviewTarget,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::github::manvi_review::ManviReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::github::manvi_review::review_pull_request(
            &workbench, &repo_path, number, &head_oid, consent, &confirmed,
        )
    })
    .await
}

/// Has Manvi review a local `base..head` branch range before opening a pull
/// request. Enforces the same opt-in setting, policy lock, egress consent,
/// model confirmation, and secret scan as [`cmd_github_manvi_review`].
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_github_manvi_review_branch(
    repo_path: String,
    base_ref: String,
    head_ref: String,
    title: String,
    body: String,
    consent: bool,
    confirmed: crate::github::manvi_review::ManviReviewTarget,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::github::manvi_review::ManviReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::github::manvi_review::review_local_branch(
            &workbench, &repo_path, &base_ref, &head_ref, &title, &body, consent, &confirmed,
        )
    })
    .await
}

/// One page of a pull request's changed files, for a diff too large to load
/// whole. Read-only and ungated, like [`cmd_github_pr_diff`].
#[tauri::command(async)]
pub async fn cmd_github_pr_files(
    repo_path: String,
    number: u64,
    page: u32,
) -> Result<crate::github::PullRequestFilesPage, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_files(&repo_path, number, page)).await
}

/// One file's part of a pull request's diff, for a file whose patch
/// [`cmd_github_pr_files`] left out. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_file_diff(
    repo_path: String,
    number: u64,
    file_path: String,
) -> Result<crate::github::PullRequestFileDiff, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_file_diff(&repo_path, number, &file_path))
        .await
}

/// Lists commits in a pull request via `pulls/{number}/commits` for single-commit
/// and incremental range filtering. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_commits(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestCommitsReport, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_commits(&repo_path, number)).await
}

/// Compares two commits or refs via `compare/{base}...{head}` for single-commit
/// or incremental pull request review. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_compare(
    repo_path: String,
    base: String,
    head: String,
) -> Result<crate::github::PullRequestCompare, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_compare(&repo_path, &base, &head)).await
}

/// Fetches decoded file content from GitHub (`contents/{path}?ref=...` or
/// `git/blobs/{sha}`) for remote hunk context expansion and missing-patch inspection.
/// Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_file_content(
    repo_path: String,
    file_path: String,
    ref_name: String,
    blob_sha: Option<String>,
) -> Result<crate::github::PullRequestFileContent, IpcError> {
    off_thread(move || {
        crate::github::fetch_pull_request_file_content(
            &repo_path,
            &file_path,
            &ref_name,
            blob_sha.as_deref(),
        )
    })
    .await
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
    is_actions_job: Option<bool>,
) -> crate::github::CheckRunLogsReport {
    let fallback_head = head_oid.clone();
    let is_actions = is_actions_job.unwrap_or(true);
    off_thread(move || {
        Ok::<_, String>(crate::github::fetch_check_run_logs_cached(
            &repo_path,
            check_run_id,
            &head_oid,
            is_actions,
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
    head_ref: Option<String>,
) -> Result<crate::github::pr_preflight::PrPreflightReport, IpcError> {
    off_thread(move || {
        crate::github::pr_preflight::preflight_against(
            &repo_path,
            number,
            base_ref.as_deref(),
            BaseSource::Read,
            head_ref.as_deref(),
        )
    })
    .await
}

/// Cross-PR conflict detection and DevMap topological merge ordering across
/// open pull requests. Uses per-call staging refs and quarantined `merge-tree`.
#[tauri::command(async)]
pub async fn cmd_github_pr_order(
    repo_path: String,
    pr_numbers: Option<Vec<u64>>,
) -> Result<crate::github::pr_order::PrOrderReport, IpcError> {
    off_thread(move || {
        crate::github::pr_order::order_pull_requests(&repo_path, pr_numbers.as_deref())
    })
    .await
}

/// Syncs remote pull request head refs into `refs/waylode/pr/<n>/head` (or
/// reports already-fetched local refs when `offline` is true).
#[tauri::command(async)]
pub async fn cmd_github_pr_sync_refs(
    repo_path: String,
    remote: Option<String>,
    pr_numbers: Option<Vec<u64>>,
    offline: Option<bool>,
) -> Result<crate::github::orchestrate::PrSyncResult, IpcError> {
    off_thread(move || {
        let offline = offline.unwrap_or(false);
        let effective_remote = if offline {
            remote
        } else {
            let remote_name =
                crate::github::orchestrate::resolve_sync_remote(&repo_path, remote.as_deref())?;
            let argv = crate::github::orchestrate::sync_pr_refs_fetch_argv(&remote_name);
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let _policy = guard(&repo_path, &refs)?;
            Some(remote_name)
        };
        let req = crate::github::orchestrate::PrSyncRequest {
            repo_path,
            remote: effective_remote,
            pr_numbers: pr_numbers.unwrap_or_default(),
            offline,
        };
        crate::github::orchestrate::sync_pr_refs(&req)
    })
    .await
}

/// Runs 2-stage local PR duplicate clustering (`git patch-id --stable` plus
/// Type-1/2/3 AST diff fingerprinting) strictly against locally fetched refs.
#[tauri::command(async)]
pub async fn cmd_github_pr_cluster(
    repo_path: String,
    base_ref: Option<String>,
    locked_branches: Option<Vec<String>>,
) -> Result<crate::github::orchestrate::PrClusterResult, IpcError> {
    off_thread(move || {
        let req = crate::github::orchestrate::PrClusterRequest {
            repo_path,
            base_ref,
            locked_branches: locked_branches.unwrap_or_default(),
        };
        crate::github::orchestrate::cluster_prs(&req)
    })
    .await
}

/// Runs cumulative speculative merge simulation inside `ObjectQuarantine` and
/// returns a deterministic, SHA-256 `plan_hash`-pinned dry-run plan. A person
/// may pick a `dependency_policy` here and in [`cmd_github_pr_execute_plan`];
/// MCP and the command line always plan and execute with the strict one.
#[tauri::command(async)]
pub async fn cmd_github_pr_plan_dry_run(
    repo_path: String,
    base_ref: Option<String>,
    merge_method: Option<crate::github::orchestrate::PrMergeMethod>,
    delete_branch: Option<bool>,
    locked_branches: Option<Vec<String>>,
    dependency_policy: Option<crate::github::orchestrate::PrDependencyPolicy>,
) -> Result<crate::github::orchestrate::PrDryRunPlan, IpcError> {
    off_thread(move || {
        let req = crate::github::orchestrate::PrPlanRequest {
            repo_path,
            base_ref,
            merge_method: merge_method.unwrap_or_default(),
            delete_branch: delete_branch.unwrap_or(false),
            locked_branches: locked_branches.unwrap_or_default(),
            dependency_policy: app_dependency_policy(dependency_policy.unwrap_or_default()),
            auto_resolve: crate::tool_config::personal_auto_resolve_conflicts(),
        };
        crate::github::orchestrate::plan_dry_run(&req)
    })
    .await
}

/// Executes an approved PR dry-run plan via `gh`, through the same
/// [`crate::github::orchestrate::execute_plan`] the MCP tool and `wl pr
/// execute` call: repository trust, an `approval_receipt` naming the plan, a
/// matching `plan_hash`, a pinned head for every merged or closed PR, the
/// command gate on every merge and close command line, and the fresh preflight
/// merge gate before each merge. A refusal is a typed `PrExecutionRefusal`.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_github_pr_execute_plan(
    repo_path: String,
    plan_hash: String,
    approval_receipt: String,
    approved_by: Option<String>,
    base_ref: Option<String>,
    merge_method: Option<crate::github::orchestrate::PrMergeMethod>,
    delete_branch: Option<bool>,
    locked_branches: Option<Vec<String>>,
    dependency_policy: Option<crate::github::orchestrate::PrDependencyPolicy>,
    expected_head_shas: Option<std::collections::BTreeMap<u64, String>>,
    rate_limit_delay_ms: Option<u64>,
    admin: Option<bool>,
    repository: Option<String>,
) -> Result<crate::github::orchestrate::PrExecuteResult, IpcError> {
    off_thread(move || {
        // A click in the panel: admit the rest of this command body as
        // interactive work for this repository (process admission priority
        // and the follow-up refresh), as `cmd_github_pr_action` does through
        // `policy::guard`. It changes no gate: `execute_plan` still judges
        // every command line through `harness::guard_command`.
        crate::engine::process::mark_user_action(&repo_path);
        let req = crate::github::orchestrate::PrExecuteRequest {
            repo_path,
            repository,
            plan_hash,
            approval_receipt,
            approved_by,
            base_ref,
            merge_method: merge_method.unwrap_or_default(),
            delete_branch: delete_branch.unwrap_or(false),
            locked_branches: locked_branches.unwrap_or_default(),
            dependency_policy: app_dependency_policy(dependency_policy.unwrap_or_default()),
            expected_head_shas: expected_head_shas.unwrap_or_default(),
            rate_limit_delay_ms,
            admin: admin.unwrap_or(false),
            approval_ticket: None,
        };
        crate::github::orchestrate::execute_plan_with_desktop_approval(&req, app_action())
    })
    .await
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

/// One paginated page of a pull request's GraphQL conversation timeline
/// (issue comments, reviews, and inline review comments). Read-only and
/// lazily loaded when the reviewer opens the Conversation tab.
#[tauri::command(async)]
pub async fn cmd_github_pr_timeline(
    repo_path: String,
    number: u64,
    after: Option<String>,
    page_size: Option<u32>,
) -> Result<crate::github::PullRequestTimelinePage, IpcError> {
    off_thread(move || {
        crate::github::fetch_pull_request_timeline(&repo_path, number, after.as_deref(), page_size)
    })
    .await
}

/// A pull request's review threads: the inline conversations on its diff.
/// Read-only and lazily loaded when the reviewer opens the Files tab.
#[tauri::command(async)]
pub async fn cmd_github_pr_threads(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestThreadsReport, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_threads(&repo_path, number)).await
}

/// Which files of a pull request the reader has marked viewed on GitHub.
/// Read-only and lazily loaded with the review threads.
#[tauri::command(async)]
pub async fn cmd_github_pr_viewed_files(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestViewedFiles, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_viewed_files(&repo_path, number)).await
}

/// Verifies that the non-GitHub forge repository shown on screen still matches
/// the checkout's active non-GitHub remote, mirroring `shown_github_remote`.
fn verify_shown_non_github_forge(
    repo: &crate::github::forge::ForgeRepoRef,
    shown: &str,
) -> Result<(), CommandError> {
    let shown = shown.trim();
    let expected_full = format!("{}/{}", repo.host, repo.full_path);
    let expected_owner_name = format!("{}/{}/{}", repo.host, repo.owner, repo.name);
    if shown.is_empty() {
        return Err(CommandError::plain(format!(
            "Waylode doesn't know which {} repository this page was showing, so nothing was sent. Refresh and try again.",
            repo.kind.label()
        )));
    }
    if !expected_full.eq_ignore_ascii_case(shown)
        && !expected_owner_name.eq_ignore_ascii_case(shown)
    {
        return Err(CommandError::plain(format!(
            "This page shows {shown}, but this checkout's {} repository is now {expected_full}, so nothing was sent. Refresh and try again.",
            repo.kind.label()
        )));
    }
    Ok(())
}

/// Resolves the local source branch for creating a non-GitHub PR/MR.
fn resolve_non_github_source_branch(
    repo_path: &str,
    head: Option<&str>,
) -> Result<String, CommandError> {
    if let Some(branch) = head.map(str::trim).filter(|b| !b.is_empty()) {
        return Ok(branch.to_string());
    }
    crate::engine::GitReader::current_branch(repo_path)?.ok_or_else(|| {
        CommandError::plain("Check out a local branch before opening a pull or merge request.")
    })
}

/// Executes a write action on a non-GitHub forge (GitLab/Bitbucket) with the
/// same `PrCoordinator` preflight gates, live head SHA verification, and policy
/// gate checks used by GitHub actions.
fn run_non_github_pr_action(
    repo_path: &str,
    named: &crate::github::forge::NamedForgeRemote,
    action: &crate::github::PrAction,
    shown_repository: &str,
) -> Result<Guarded<String>, CommandError> {
    let repo = &named.repo;
    verify_shown_non_github_forge(repo, shown_repository)?;
    let provider = crate::github::forge::non_github_provider(repo.kind)?;
    let caps = provider.capabilities();
    let coordinator = crate::github::PrCoordinator::for_repo(repo_path);

    let (policy, output) = match action {
        crate::github::PrAction::Create {
            title,
            body,
            base,
            draft,
            override_preflight,
            override_reason,
            head,
            head_remote,
            labels,
            ..
        } => {
            if !caps.create {
                return Err(CommandError::plain(format!(
                    "{} does not support creating {}s yet.",
                    repo.kind.label(),
                    repo.kind.pr_noun().to_ascii_lowercase()
                )));
            }
            let source_branch = resolve_non_github_source_branch(repo_path, head.as_deref())?;
            crate::github::forge::ensure_head_in_project(
                repo_path,
                named,
                &source_branch,
                head_remote.as_deref(),
            )?;
            coordinator.enforce_create_gate(
                repo_path,
                &crate::github::PrCreateGate {
                    head_ref: Some(&source_branch),
                    base_ref: base,
                    base_source: BaseSource::Read,
                    is_draft: *draft,
                    override_preflight: *override_preflight,
                    override_reason: override_reason.as_deref(),
                },
            )?;
            let argv = crate::github::forge::forge_create_pr_argv(repo, &source_branch, base)?;
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = guard(repo_path, &words)?;
            let created = provider.create_pull_request(
                repo,
                &crate::github::forge::ForgeCreatePrInput {
                    title: title.clone(),
                    body: body.clone(),
                    source_branch,
                    target_branch: base.clone(),
                    draft: *draft,
                    labels: labels.clone(),
                },
            )?;
            (policy, created.url)
        }
        crate::github::PrAction::Review {
            number,
            verdict,
            body,
            commit_id,
            comments,
        } => match verdict {
            // Sent as a plain note, either would look done and not be.
            crate::github::PrReviewVerdict::RequestChanges => {
                return Err(CommandError::plain(format!(
                    "Requesting changes is not supported on {} yet, so nothing was sent.",
                    repo.kind.label()
                )));
            }
            _ if !comments.is_empty() => {
                return Err(CommandError::plain(format!(
                    "Inline comments are not supported on {} yet, so nothing was sent.",
                    repo.kind.label()
                )));
            }
            crate::github::PrReviewVerdict::Approve => {
                if !caps.approve {
                    return Err(CommandError::plain(format!(
                        "{} does not support approving {}s yet.",
                        repo.kind.label(),
                        repo.kind.pr_noun().to_ascii_lowercase()
                    )));
                }
                let expected_sha = commit_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CommandError::plain(format!(
                            "Refusing to approve {} #{number} without a reviewed head commit SHA.",
                            repo.kind.pr_noun().to_ascii_lowercase()
                        ))
                    })?;
                // Verify live head SHA before asking the policy gate, mirroring
                // GitHub's `ensure_approval_head` so a moved head leaves no gate record.
                let live_detail = provider.view_pull_request(repo, *number)?;
                if live_detail.head_oid.trim().is_empty()
                    || !live_detail.head_oid.eq_ignore_ascii_case(expected_sha)
                {
                    return Err(CommandError::plain(format!(
                        "{} #{number} head moved to {} (expected {}); refresh and review the new commits before approving.",
                        repo.kind.pr_noun(),
                        live_detail.head_oid.get(..7).unwrap_or("an unknown commit"),
                        expected_sha.get(..7).unwrap_or(expected_sha),
                    )));
                }
                let argv = crate::github::forge::forge_approve_pr_argv(repo, *number)?;
                let words: Vec<&str> = argv.iter().map(String::as_str).collect();
                let policy = guard(repo_path, &words)?;
                // The note is judged before the approval is sent, so a refused
                // note does not leave an approval behind.
                let with_note = !body.trim().is_empty();
                if with_note {
                    crate::github::forge::validate_forge_note_body(body)?;
                    let note_argv = crate::github::forge::forge_post_note_argv(repo, *number)?;
                    let note_words: Vec<&str> = note_argv.iter().map(String::as_str).collect();
                    guard(repo_path, &note_words)?;
                }
                let mut output = provider.approve_pull_request(repo, *number, expected_sha)?;
                if with_note {
                    // Approved already: a note that failed must not read as no approval.
                    match provider.post_note(repo, *number, body) {
                        Ok(_) => output.push_str(" (with note)"),
                        Err(err) => output
                            .push_str(&format!(" (the note was not posted: {})", err.message())),
                    }
                }
                (policy, output)
            }
            crate::github::PrReviewVerdict::Comment => {
                crate::github::forge::validate_forge_note_body(body)?;
                let argv = crate::github::forge::forge_post_note_argv(repo, *number)?;
                let words: Vec<&str> = argv.iter().map(String::as_str).collect();
                let policy = guard(repo_path, &words)?;
                let receipt = provider.post_note(repo, *number, body)?;
                (policy, receipt.url.unwrap_or(receipt.id))
            }
        },
        crate::github::PrAction::Comment { number, body } => {
            crate::github::forge::validate_forge_note_body(body)?;
            let argv = crate::github::forge::forge_post_note_argv(repo, *number)?;
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = guard(repo_path, &words)?;
            let receipt = provider.post_note(repo, *number, body)?;
            (policy, receipt.url.unwrap_or(receipt.id))
        }
        crate::github::PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid,
            override_preflight,
            override_reason,
        } => {
            if !caps.merge {
                return Err(CommandError::plain(format!(
                    "{} does not support merging {}s yet.",
                    repo.kind.label(),
                    repo.kind.pr_noun().to_ascii_lowercase()
                )));
            }
            let expected_sha = head_oid.trim();
            if expected_sha.is_empty() {
                return Err(CommandError::plain(format!(
                    "Refusing to merge {} #{number} without a reviewed head commit SHA.",
                    repo.kind.pr_noun().to_ascii_lowercase()
                )));
            }
            coordinator.enforce_merge_gate(
                repo_path,
                *number,
                expected_sha,
                *override_preflight,
                override_reason.as_deref(),
            )?;
            let argv = crate::github::forge::forge_merge_pr_argv(repo, *number)?;
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = guard(repo_path, &words)?;
            let output = provider.merge_pull_request(
                repo,
                *number,
                &crate::github::forge::ForgeMergePrInput {
                    head_oid: expected_sha.to_string(),
                    method: *method,
                    delete_branch: *delete_branch,
                },
            )?;
            (policy, output)
        }
        _ => {
            return Err(CommandError::plain(format!(
                "This action is not supported on {} yet.",
                repo.kind.label()
            )));
        }
    };

    crate::lappi::pr_triage::record_pr_triage_outcome(repo_path, action);
    Ok(Guarded { policy, output })
}

/// Creates, reviews, comments on, edits, answers review threads of, closes,
/// reopens, updates or merges a pull request through gh. Each is published on
/// GitHub, so the frontend confirms first; the reader's own viewed mark on a
/// file is the one that is not. The argv is built once. The gate judges it, and
/// for a review sent through the API also the `gh pr review` line that means
/// the same ([`crate::github::pr_action_gate_lines`]). `repository` names the one the page was showing:
/// when the checkout now works with another, nothing is sent.
#[tauri::command(async)]
pub async fn cmd_github_pr_action(
    repo_path: String,
    action: crate::github::PrAction,
    repository: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        if crate::github::discover_github_remote(&repo_path)?.is_none() {
            if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
                if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                    return run_non_github_pr_action(&repo_path, &named, &action, &repository);
                }
            }
        }
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
        let mut created_from = None;
        let argv = match &action {
            crate::github::PrAction::ToggleChecklistItem {
                number,
                item_index,
                expected_checked,
                expected_body,
                ..
            } => {
                let current = crate::github::fetch_pr_body(&repo_path, &remote, *number)?;
                let patched = crate::github::patch_checklist_item_body(
                    &current,
                    expected_body,
                    *item_index,
                    *expected_checked,
                )?;
                crate::github::pr_edit_body_argv(&remote, *number, &patched)?
            }
            crate::github::PrAction::Edit {
                number,
                title,
                body: Some(body),
                expected_body: Some(expected_body),
                base,
            } => {
                let current = crate::github::fetch_pr_body(&repo_path, &remote, *number)?;
                let merged = crate::github::merge_edited_pr_body(&current, expected_body, body)?;
                let edit = crate::github::PrAction::Edit {
                    number: *number,
                    title: title.clone(),
                    body: Some(merged),
                    expected_body: Some(expected_body.clone()),
                    base: base.clone(),
                };
                crate::github::pr_action_argv(&remote, &edit, None)?
            }
            crate::github::PrAction::Create { .. } => {
                let (named, branch) =
                    crate::github::resolve_create_head(&repo_path, &remote, &action)?;
                created_from = Some(branch);
                crate::github::pr_action_argv(&remote, &named, None)?
            }
            _ => crate::github::pr_action_argv(&remote, &action, None)?,
        };
        let stdin = crate::github::pr_action_stdin(&action)?;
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
                    &crate::github::PrCreateGate {
                        head_ref: created_from.as_deref(),
                        base_ref: base,
                        base_source: BaseSource::Read,
                        is_draft: draft,
                        override_preflight,
                        override_reason: override_reason.as_deref(),
                    },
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
            crate::github::PrAction::EnableAutoMerge {
                number,
                ref head_oid,
                override_preflight,
                ref override_reason,
                ..
            } => {
                coordinator.enforce_auto_merge_gate(
                    &repo_path,
                    number,
                    head_oid,
                    override_preflight,
                    override_reason.as_deref(),
                )?;
            }
            crate::github::PrAction::Review { .. }
            | crate::github::PrAction::Comment { .. }
            | crate::github::PrAction::ToggleChecklistItem { .. }
            | crate::github::PrAction::ReplyThread { .. }
            | crate::github::PrAction::ResolveThread { .. }
            | crate::github::PrAction::Ready { .. }
            | crate::github::PrAction::Edit { .. }
            | crate::github::PrAction::Close { .. }
            | crate::github::PrAction::Reopen { .. }
            | crate::github::PrAction::UpdateBranch { .. }
            | crate::github::PrAction::DisableAutoMerge { .. }
            | crate::github::PrAction::SetFileViewed { .. } => {}
        }
        // Read before the gate is asked, so a head that moved leaves no record
        // of an approval.
        crate::github::ensure_approval_head(&repo_path, &remote, &action)?;
        let lines = crate::github::pr_action_gate_lines(&remote, &action, &argv);
        let repo_slug = remote.slug();
        let policy = crate::github::judge_pr_action(&lines, |words| {
            guard_confirmed_pr_line(&repo_path, &repo_slug, &action, words)
        })?;
        let output = crate::github::run_pr_action(&repo_path, &argv, stdin.as_deref())?;
        crate::lappi::pr_triage::record_pr_triage_outcome(&repo_path, &action);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Asks whether `action` could open its pull request, and sends nothing: the
/// create gate reads the branch it opens from, and policy judges the
/// `gh pr create` line. Asked before that branch is pushed, so a refusal leaves
/// nothing published. [`cmd_github_pr_action`] asks both again when it sends.
///
/// `base_remote` is the remote the base branch is pushed to in the same go, as in
/// a stack: the local one is then what the merge is checked against.
/// `base_in_stack` says the base is a branch of a stack, pushed now or before. It
/// has to be in `repository` ([`crate::github::check_stack_base`]). For an edit
/// that changes the base, that is all there is to check.
#[tauri::command(async)]
pub async fn cmd_github_pr_create_check(
    repo_path: String,
    action: crate::github::PrAction,
    repository: String,
    base_remote: Option<String>,
    base_in_stack: Option<bool>,
) -> Result<(), IpcError> {
    off_thread(move || {
        if crate::github::discover_github_remote(&repo_path)?.is_none() {
            if let Some(named) = crate::github::forge::discover_named_forge_remote(&repo_path)? {
                if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                    verify_shown_non_github_forge(&named.repo, &repository)?;
                    let provider = crate::github::forge::non_github_provider(named.repo.kind)?;
                    if !provider.capabilities().create {
                        return Err(CommandError::plain(format!(
                            "{} does not support creating {}s yet.",
                            named.repo.kind.label(),
                            named.repo.kind.pr_noun().to_ascii_lowercase()
                        )));
                    }
                    let crate::github::PrAction::Create {
                        base,
                        draft,
                        override_preflight,
                        override_reason,
                        head,
                        head_remote,
                        ..
                    } = &action
                    else {
                        return Err("Only a new pull request is checked before it is sent".into());
                    };
                    let branch = resolve_non_github_source_branch(&repo_path, head.as_deref())?;
                    crate::github::forge::ensure_head_in_project(
                        &repo_path,
                        &named,
                        &branch,
                        head_remote.as_deref(),
                    )?;
                    crate::github::PrCoordinator::for_repo(&repo_path).check_create_gate(
                        &repo_path,
                        &crate::github::PrCreateGate {
                            head_ref: Some(&branch),
                            base_ref: base,
                            base_source: if base_remote.is_some() {
                                BaseSource::Local
                            } else {
                                BaseSource::Read
                            },
                            is_draft: *draft,
                            override_preflight: *override_preflight,
                            override_reason: override_reason.as_deref(),
                        },
                    )?;
                    let argv =
                        crate::github::forge::forge_create_pr_argv(&named.repo, &branch, base)?;
                    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
                    guard(&repo_path, &words)?;
                    return Ok(());
                }
            }
        }
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
        let check_base = |base: &str| match base_remote.as_deref() {
            None if !base_in_stack.unwrap_or(false) => Ok(()),
            pushed_to => crate::github::check_stack_base(&repo_path, &remote, base, pushed_to),
        };
        if let crate::github::PrAction::Edit {
            base: Some(base), ..
        } = &action
        {
            return check_base(base);
        }
        let (named, branch) = crate::github::resolve_create_head(&repo_path, &remote, &action)?;
        let argv = crate::github::pr_action_argv(&remote, &named, None)?;
        let crate::github::PrAction::Create {
            base,
            draft,
            override_preflight,
            override_reason,
            ..
        } = &action
        else {
            return Err("Only a new pull request is checked before it is sent".into());
        };
        check_base(base)?;
        crate::github::PrCoordinator::for_repo(&repo_path).check_create_gate(
            &repo_path,
            &crate::github::PrCreateGate {
                head_ref: Some(&branch),
                base_ref: base,
                base_source: if base_remote.is_some() {
                    BaseSource::Local
                } else {
                    BaseSource::Read
                },
                is_draft: *draft,
                override_preflight: *override_preflight,
                override_reason: override_reason.as_deref(),
            },
        )?;
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        guard_confirmed_pr_line(&repo_path, &remote.slug(), &named, &words)?;
        Ok(())
    })
    .await
}

/// Asks the gate about one line of a pull request action a person confirmed,
/// with a ticket signed for that line when the action takes one. The check before
/// a push and the action itself both come here, so that the check answers what
/// the action will be told. A ticket is good for one question: each signs its own.
fn guard_confirmed_pr_line(
    repo_path: &str,
    repo_slug: &str,
    action: &crate::github::PrAction,
    words: &[&str],
) -> Result<crate::harness::PolicyVerdict, crate::ipc_error::CommandError> {
    if let Some(item) = desktop_ticket_item_for_pr_action(action, words) {
        if let Some(ticket) = crate::harness::approval_ticket::mint_desktop_ticket(
            app_action(),
            repo_slug,
            vec![item],
            None,
        )? {
            return guard_with_ticket(repo_path, words, &ticket);
        }
    }
    guard(repo_path, words)
}

/// Builds the single-item `BulkPlanItem` for a desktop-confirmed PR write gate
/// line (`create`, `review`, `api_mutation`, or `merge`, with or without
/// `--auto`). Returns `None` for actions that do not require an Ed25519 PR write
/// approval ticket.
fn desktop_ticket_item_for_pr_action(
    action: &crate::github::PrAction,
    words: &[&str],
) -> Option<crate::harness::approval_ticket::BulkPlanItem> {
    let is_gh_api = words.len() >= 2 && words[0] == "gh" && words[1] == "api";
    let is_gh_pr = words.len() >= 3 && words[0] == "gh" && words[1] == "pr";
    match action {
        crate::github::PrAction::Create { .. } if is_gh_pr && words[2] == "create" => {
            Some(crate::harness::approval_ticket::BulkPlanItem {
                number: 0,
                action: "create".to_string(),
                head_oid: String::new(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            })
        }
        crate::github::PrAction::Review {
            number, commit_id, ..
        } => {
            let ticket_action = if is_gh_api {
                "api_mutation"
            } else if is_gh_pr && words[2] == "review" {
                "review"
            } else {
                return None;
            };
            Some(crate::harness::approval_ticket::BulkPlanItem {
                number: *number,
                action: ticket_action.to_string(),
                head_oid: commit_id.clone().unwrap_or_default(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            })
        }
        crate::github::PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid,
            ..
        } if is_gh_pr && words[2] == "merge" => Some(merge_ticket_item(
            *number,
            *method,
            head_oid,
            *delete_branch,
        )),
        // `gh pr merge --auto`: GitHub can merge at once, so it takes the
        // ticket of a merge.
        crate::github::PrAction::EnableAutoMerge {
            number,
            method,
            head_oid,
            ..
        } if is_gh_pr && words[2] == "merge" => {
            Some(merge_ticket_item(*number, *method, head_oid, false))
        }
        _ => None,
    }
}

/// The ticket item of one pull request merge.
fn merge_ticket_item(
    number: u64,
    method: crate::github::PrMergeMethod,
    head_oid: &str,
    delete_branch: bool,
) -> crate::harness::approval_ticket::BulkPlanItem {
    let method = match method {
        crate::github::PrMergeMethod::Merge => "merge",
        crate::github::PrMergeMethod::Squash => "squash",
        crate::github::PrMergeMethod::Rebase => "rebase",
    };
    crate::harness::approval_ticket::BulkPlanItem {
        number,
        action: "merge".to_string(),
        head_oid: head_oid.to_string(),
        method: method.to_string(),
        delete_branch,
        comment: String::new(),
    }
}

/// Makes the remote called `name` the one every GitHub feature uses, through
/// `gh repo set-default`, so gh in a terminal works with the same repository.
#[tauri::command(async)]
pub async fn cmd_github_set_default_remote(
    repo_path: String,
    name: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let argv = crate::github::set_default_remote_argv(&repo_path, &name)?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::set_default_remote(&repo_path, &argv)?;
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

/// The failed jobs of one workflow run and the steps that failed in them.
/// Read-only and ungated; an unavailable report says why.
#[tauri::command(async)]
pub async fn cmd_github_run_failed_jobs(
    repo_path: String,
    run_id: u64,
) -> crate::github::actions::FailedRunJobsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::actions::load_failed_run_jobs(
            &repo_path, run_id,
        ))
        .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::actions::FailedRunJobsReport::unavailable(run_id, e))
}

/// Dispatches a workflow (`gh workflow run <selector> --ref <ref>`), after
/// the command gate has judged the exact line. The selector is the workflow's
/// file path from the listing; only dispatchable workflows succeed upstream.
#[tauri::command(async)]
pub async fn cmd_github_trigger_workflow(
    repo_path: String,
    workflow: String,
    git_ref: String,
    repository: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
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

/// Re-runs a workflow run (`gh run rerun <id>`, `--failed`, or `--job <job_id>`),
/// gated like every action.
#[tauri::command(async)]
pub async fn cmd_github_rerun_run(
    repo_path: String,
    run_id: u64,
    repository: String,
    mode: Option<String>,
    job_id: Option<u64>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
        let rerun_mode = crate::github::actions::RerunMode::from_ipc(mode.as_deref(), job_id)?;
        let argv_owned = crate::github::actions::rerun_run_argv(&remote, run_id, rerun_mode)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output =
            crate::github::actions::rerun_workflow_run(&repo_path, &remote, run_id, rerun_mode)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Cancels an in-flight workflow run (`gh run cancel <id>`), gated.
#[tauri::command(async)]
pub async fn cmd_github_cancel_run(
    repo_path: String,
    run_id: u64,
    repository: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = crate::github::shown_github_remote(&repo_path, &repository)?;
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
mod desktop_ticket_tests {
    use super::*;

    #[test]
    fn mint_desktop_ticket_returns_signed_ticket_for_api_mutation_review() {
        let item = crate::harness::approval_ticket::BulkPlanItem {
            number: 42,
            action: "api_mutation".to_string(),
            head_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        };
        let minted = crate::harness::approval_ticket::mint_desktop_ticket(
            app_action(),
            "acme/gitpulse",
            vec![item.clone()],
            None,
        )
        .expect("mint_desktop_ticket should succeed");
        let ticket = minted
            .expect("mint_desktop_ticket must return Some when CONTRACT_TAKES_TICKETS is true");
        assert_eq!(ticket.repo, "acme/gitpulse");
        assert_eq!(ticket.items, vec![item]);
        assert!(!ticket.signature.is_empty());
    }

    /// `gh pr merge --auto` is a merge line too, and is refused without a ticket.
    #[test]
    fn a_merge_and_an_auto_merge_both_carry_a_ticket() {
        let remote = crate::github::GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "app".into(),
        };
        let head_oid = "a".repeat(40);
        let method = crate::github::PrMergeMethod::Squash;
        for action in [
            crate::github::PrAction::Merge {
                number: 42,
                method,
                delete_branch: false,
                head_oid: head_oid.clone(),
                override_preflight: false,
                override_reason: None,
            },
            crate::github::PrAction::EnableAutoMerge {
                number: 42,
                method,
                head_oid: head_oid.clone(),
                override_preflight: false,
                override_reason: None,
            },
        ] {
            let argv = crate::github::pr_action_argv(&remote, &action, None).expect("argv");
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let item = desktop_ticket_item_for_pr_action(&action, &words)
                .unwrap_or_else(|| panic!("no ticket for {words:?}"));
            assert_eq!(item, merge_ticket_item(42, method, &head_oid, false));
            assert_eq!(
                (item.action.as_str(), item.method.as_str()),
                ("merge", "squash")
            );
        }
    }
}
