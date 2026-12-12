//! GitHub, Firebase and local CI commands.

use super::*;
use crate::ipc_error::CommandError;

/// Lists repositories accessible to the authenticated `gh` user for the clone modal.
///
/// Runs off the async worker pool because `gh repo list` talks to the network.
/// Like [`cmd_remote_context`], returns a structured report with `cli_present`
/// and `error` instead of rejecting IPC.
#[tauri::command(async)]
pub async fn cmd_github_list_repos() -> GitHubRepoListReport {
    off_thread(move || Ok::<_, String>(list_github_repos()).map_err(CommandError::from))
        .await
        .map_err(|e| e.message)
        .unwrap_or_else(|e| GitHubRepoListReport {
            cli_present: false,
            repos: Vec::new(),
            error: Some(e),
        })
}

#[tauri::command(async)]
pub async fn cmd_remote_context(
    repo_path: String,
    remote_name: Option<String>,
) -> crate::github::forge::RemoteContext {
    // Loading remote context may shell out to `gh` (GitHub) or perform bounded
    // HTTPS calls (GitLab, Bitbucket, Gitea, Forgejo), so run off the async worker.
    let persist_repo = repo_path.clone();
    let ctx = off_thread(move || {
        let registry = crate::github::forge::ForgeRegistry::new();
        Ok::<_, String>(registry.load_remote_context(&repo_path, remote_name.as_deref()))
            .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::forge::RemoteContext::unavailable(Some(e), Vec::new()));
    // Cache a redacted copy for the offline `waylode-mcp` forge snapshot read.
    if let Err(err) = crate::github::snapshot::persist_remote_context(&persist_repo, &ctx) {
        log::debug!(target: "github", "forge snapshot persist skipped: {err}");
    }
    ctx
}

/// The workflow-run listing alone, for the live delivery poll.
///
/// One `gh` call where [`cmd_github_context`] makes four, because this one is
/// on a repeating timer while a run is in flight. Like every other report
/// here it carries its own failure rather than rejecting, and `checked:
/// false` is what stops a failed poll from rendering as "no runs".
#[tauri::command(async)]
pub async fn cmd_github_runs(
    repo_path: String,
    remote_name: Option<String>,
) -> crate::github::GitHubRunsReport {
    // Only the default remote's runs feed the offline snapshot; a listing for
    // a remote the person switched to must not replace it.
    let persist_repo = remote_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        .then(|| repo_path.clone());
    let report = off_thread(move || {
        Ok::<_, String>(crate::github::load_workflow_runs_report_for_remote(
            &repo_path,
            remote_name.as_deref(),
        ))
        .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::GitHubRunsReport {
        available: false,
        checked: false,
        cli_present: false,
        host: String::new(),
        owner: String::new(),
        repo: String::new(),
        runs: Vec::new(),
        truncated: false,
        total_count: None,
        has_more: false,
        next_cursor: None,
        error: Some(e),
        went_red: Vec::new(),
    });
    if let Some(persist_repo) = persist_repo {
        if let Err(err) = crate::github::snapshot::persist_github_runs(&persist_repo, &report) {
            log::debug!(target: "github", "forge runs snapshot persist skipped: {err}");
        }
    }
    report
}

/// Fetch one page of open GitHub pull requests via GraphQL cursor pagination.
#[tauri::command(async)]
pub async fn cmd_github_prs_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
    remote_name: Option<String>,
) -> Result<crate::github::PullRequestsPage, IpcError> {
    off_thread(move || {
        crate::github::load_prs_page(
            &repo_path,
            remote_name.as_deref(),
            cursor.as_deref(),
            page_size,
        )
    })
    .await
}

/// Fetch one page of open GitHub issues via GraphQL cursor pagination.
#[tauri::command(async)]
pub async fn cmd_github_issues_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
    remote_name: Option<String>,
) -> Result<crate::github::IssuesPage, IpcError> {
    off_thread(move || {
        crate::github::load_issues_page(
            &repo_path,
            remote_name.as_deref(),
            cursor.as_deref(),
            page_size,
        )
    })
    .await
}

/// Fetch one page of GitHub releases via GraphQL cursor pagination.
#[tauri::command(async)]
pub async fn cmd_github_releases_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
    remote_name: Option<String>,
) -> Result<crate::github::ReleasesPage, IpcError> {
    off_thread(move || {
        crate::github::load_releases_page(
            &repo_path,
            remote_name.as_deref(),
            cursor.as_deref(),
            page_size,
        )
    })
    .await
}

/// Fetch one page of GitHub Actions workflows via REST pagination.
#[tauri::command(async)]
pub async fn cmd_github_workflows_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
    remote_name: Option<String>,
) -> Result<crate::github::actions::WorkflowsPage, IpcError> {
    off_thread(move || {
        crate::github::actions::load_workflows_page(
            &repo_path,
            remote_name.as_deref(),
            cursor.as_deref(),
            page_size,
        )
    })
    .await
}

/// Fetch one page of GitHub Actions workflow runs via REST pagination.
#[tauri::command(async)]
pub async fn cmd_github_runs_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
    remote_name: Option<String>,
) -> Result<crate::github::WorkflowRunsPage, IpcError> {
    off_thread(move || {
        crate::github::load_runs_page(
            &repo_path,
            remote_name.as_deref(),
            cursor.as_deref(),
            page_size,
        )
    })
    .await
}

/// Fetch one page of open Dependabot alerts via REST cursor pagination.
#[tauri::command(async)]
pub async fn cmd_github_dependabot_alerts_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
) -> Result<crate::github::DependabotAlertsPage, IpcError> {
    off_thread(move || {
        crate::github::load_dependabot_alerts_page(&repo_path, None, cursor.as_deref(), page_size)
    })
    .await
}

/// Fetch one page of open GitHub code scanning alerts via REST pagination.
#[tauri::command(async)]
pub async fn cmd_github_code_scanning_alerts_page(
    repo_path: String,
    cursor: Option<String>,
    page_size: Option<usize>,
) -> Result<crate::github::CodeScanningAlertsPage, IpcError> {
    off_thread(move || {
        crate::github::load_code_scanning_alerts_page(
            &repo_path,
            None,
            cursor.as_deref(),
            page_size,
        )
    })
    .await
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
    remote_name: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Validate before anything external runs, then judge the exact argv
        // create_issue executes — built once by the shared `issue_create_argv`
        // builder (program name included) and consumed by both the gate and
        // the executor, so the judged line can never drift from the run one.
        validate_issue_payload(&title, &body, &labels)?;
        if let Ok(named) =
            crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())
        {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let forge_repo = named.repo;
                // Same synthetic `forge <kind> ...` shape the PR-action gate
                // uses, so non-GitHub writes are judged before any HTTP call.
                let argv_owned = [
                    "forge".to_string(),
                    forge_repo.kind.as_str().to_string(),
                    "issue".to_string(),
                    "create".to_string(),
                    "--repo".to_string(),
                    format!("{}/{}", forge_repo.host, forge_repo.full_path),
                    "--title".to_string(),
                    title.clone(),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = crate::github::forge::ForgeRegistry::new()
                    .provider(forge_repo.kind)
                    .create_issue(&forge_repo, &title, &body, &labels)?;
                return Ok(Guarded { policy, output });
            }
        }
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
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
    remote_name: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        if let Ok(named) =
            crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())
        {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let (fetch_argv, local_branch) =
                    crate::github::forge::ForgeRegistry::non_github_checkout_fetch_argv(
                        &named.remote_name,
                        named.repo.kind,
                        number,
                    )?;
                let fetch_refs: Vec<&str> = fetch_argv.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &fetch_refs)?;
                let checkout_argv = ["git", "checkout", local_branch.as_str()];
                let _ = guard(&repo_path, &checkout_argv)?;
                let repo_dir = validate_repo(&repo_path)?;
                let fetch_git_args: Vec<&str> = fetch_refs[1..].to_vec();
                crate::engine::git_cli::git_text(&repo_dir, &fetch_git_args)?;
                let output = crate::engine::git_cli::git_text(
                    &repo_dir,
                    &["checkout", local_branch.as_str()],
                )?;
                return Ok(Guarded { policy, output });
            }
        }
        // GitHub path: pr_checkout_argv refuses a fabricated number before discovery, so
        // an invalid request never produces a judged-but-unexecutable line.
        // One remote discovery feeds both the gate and the executor: the
        // `--repo` the gate approved is exactly the one gh is pinned to.
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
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
    remote_name: Option<String>,
) -> Result<Guarded<crate::github::pr_worktree::PrWorktreeOpened>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |repo: &str, argv: &[&str]| -> Result<(), String> {
            let verdict = guard(repo, argv)?;
            fold.record(verdict);
            Ok(())
        };
        let opened = crate::github::pr_worktree::open_pull_request_worktree_for_remote(
            &repo_path,
            number,
            cow_caches,
            run_hooks,
            remote_name.as_deref(),
            &gate,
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

/// One pull request / merge request in detail. Read-only and ungated, like
/// [`cmd_remote_context`], dispatched via [`crate::github::forge::ForgeRegistry`].
#[tauri::command(async)]
pub async fn cmd_github_pr_view(
    repo_path: String,
    number: u64,
    remote_name: Option<String>,
) -> Result<crate::github::PullRequestDetail, IpcError> {
    off_thread(move || {
        crate::github::forge::ForgeRegistry::new().view_pull_request(
            &repo_path,
            number,
            remote_name.as_deref(),
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_github_pr_diff(
    repo_path: String,
    number: u64,
    remote_name: Option<String>,
    head_oid: Option<String>,
    cache: tauri::State<'_, crate::github::diff_cache::PrDiffIndexCache>,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    let cache = cache.inner().clone();
    off_thread(move || {
        // GitHub diffs stream through the bounded index cache (keyed by head
        // OID); other forges read the whole diff through the forge registry.
        let named = crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())?;
        if named.repo.kind == crate::github::forge::ForgeKind::GitHub {
            return crate::github::fetch_pull_request_diff_cached(
                &repo_path,
                number,
                head_oid.as_deref(),
                Some(named.remote_name.as_str()),
                &cache,
            );
        }
        crate::github::forge::ForgeRegistry::new().fetch_pull_request_diff(
            &repo_path,
            number,
            remote_name.as_deref(),
        )
    })
    .await
}

/// One page of changed files for a pull request via GitHub REST API. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_files(
    repo_path: String,
    number: u64,
    page: u32,
    per_page: u32,
) -> Result<crate::github::PullRequestFilesPage, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_files(&repo_path, number, page, per_page))
        .await
}

/// On-demand unified patch for a single pull request file when omitted from the paginated list.
/// Read-only and ungated; bounded to `MAX_PR_FILE_PATCH_BYTES`.
#[tauri::command(async)]
pub async fn cmd_github_pr_file_patch(
    repo_path: String,
    number: u64,
    file_path: String,
) -> Result<crate::github::PullRequestFilePatch, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_file_patch(&repo_path, number, &file_path))
        .await
}

/// Pull request review threads (`gh api graphql`). Read-only and lazily loaded
/// when the Files tab opens.
#[tauri::command(async)]
pub async fn cmd_github_pr_review_threads(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestReviewThreads, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_review_threads(&repo_path, number)).await
}

/// Replies to, resolves, or unresolves an existing GitHub pull request review
/// thread through `gh api graphql --input -`. Judged by the command gate first.
#[tauri::command(async)]
pub async fn cmd_github_pr_thread_action(
    repo_path: String,
    action: crate::github::PrThreadAction,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let (argv, stdin_json) = crate::github::pr_thread_action_request(&remote, &action)?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_thread_action(&repo_path, &argv, &stdin_json)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Fetches the viewer-owned `PENDING` draft review for pull request `number`
/// via GraphQL. Read-only and ungated. Published threads come from
/// `cmd_github_pr_review_threads`.
#[tauri::command(async)]
pub async fn cmd_github_pr_review_state(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestReviewState, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_review_state(&repo_path, number)).await
}

/// Runs one GitHub pending-review GraphQL mutation (start pending review,
/// add/edit/delete pending comment, submit/discard pending review). Replies
/// and resolve/unresolve on published threads go through
/// `cmd_github_pr_thread_action`. The exact `gh api graphql` argv is built
/// once, judged by `guard()`, and executed verbatim.
#[tauri::command(async)]
pub async fn cmd_github_pr_review_mutation(
    repo_path: String,
    mutation: crate::github::PrReviewMutation,
) -> Result<Guarded<crate::github::PrReviewMutationResult>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv = crate::github::pr_review_mutation_argv(&remote, &mutation)?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_review_mutation(&repo_path, &argv, &mutation)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unified diff for one commit on a pull request via the GitHub REST API.
/// Read-only and ungated, like [`cmd_github_pr_diff`].
#[tauri::command(async)]
pub async fn cmd_github_pr_commit_diff(
    repo_path: String,
    number: u64,
    commit_sha: String,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    off_thread(move || {
        crate::github::fetch_pull_request_commit_diff(&repo_path, number, &commit_sha)
    })
    .await
}

/// Paginated pull request conversation timeline (comments, reviews, and pending
/// review requests) via `gh api graphql`. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_pr_timeline(
    repo_path: String,
    number: u64,
    cursor: Option<String>,
    per_page: Option<u32>,
) -> Result<crate::github::PullRequestTimelinePage, IpcError> {
    off_thread(move || {
        crate::github::fetch_pull_request_timeline(&repo_path, number, cursor.as_deref(), per_page)
    })
    .await
}

/// Structured job and step breakdown for one workflow run (`gh run view <id> --json jobs`).
/// Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_run_jobs(
    repo_path: String,
    run_id: u64,
) -> Result<crate::github::actions::WorkflowRunJobs, IpcError> {
    off_thread(move || crate::github::actions::fetch_run_jobs(&repo_path, run_id)).await
}

/// Bounded failure log for one workflow job (`gh run view --job <id> --log-failed`).
/// Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_github_job_log(
    repo_path: String,
    job_id: u64,
) -> Result<crate::github::actions::WorkflowJobLog, IpcError> {
    off_thread(move || crate::github::actions::fetch_job_log(&repo_path, job_id)).await
}

/// Creates, reviews or merges a pull/merge request across any registered forge.
/// Every mutation is judged by the command gate (`guard(&repo_path, &refs)`) before
/// execution, and confirmed in the frontend first.
#[tauri::command(async)]
pub async fn cmd_github_pr_action(
    repo_path: String,
    action: crate::github::PrAction,
    remote_name: Option<String>,
    cache: tauri::State<'_, crate::github::diff_cache::PrDiffIndexCache>,
) -> Result<Guarded<String>, IpcError> {
    let cache = cache.inner().clone();
    off_thread(move || {
        if let Ok(named) =
            crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())
        {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let argv = crate::github::forge::ForgeRegistry::non_github_pr_action_gate_argv(
                    &named.repo,
                    &action,
                )?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = crate::github::forge::ForgeRegistry::new()
                    .execute_non_github_pr_action(&named.repo, &action)?;
                return Ok(Guarded { policy, output });
            }
        }
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
        let head = match action {
            crate::github::PrAction::Create { .. } => GitReader::current_branch(&repo_path)?,
            _ => None,
        };
        let evict_number = match &action {
            crate::github::PrAction::Merge { number, .. } => Some(*number),
            _ => None,
        };
        let (argv, stdin_json) =
            crate::github::pr_action_request(&remote, &action, head.as_deref())?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_action_with_stdin(
            &repo_path,
            &argv,
            stdin_json.as_deref().map(str::as_bytes),
        )?;
        if let Some(number) = evict_number {
            cache.evict_pr(&repo_path, number);
        }
        Ok(Guarded { policy, output })
    })
    .await
}

/// Forge-agnostic pull/merge request create and edit command routing across
/// GitHub, GitLab, and Bitbucket via [`crate::github::forge::ForgeKind`].
/// Every mutation passes through the harness command gate (`guard`) first.
#[tauri::command(async)]
pub async fn cmd_forge_pr_action(
    repo_path: String,
    repo: Option<crate::github::forge::ForgeRepoRef>,
    action: crate::github::PrAction,
    head_branch: Option<String>,
) -> Result<Guarded<crate::github::forge::ForgePrActionResult>, IpcError> {
    off_thread(move || {
        use crate::github::forge::{
            discover_forge_remote, forge_pr_action_argv, ForgeKind, ForgePrActionResult,
            ForgeRegistry,
        };
        let target_repo = match repo {
            Some(r) => r,
            None => discover_forge_remote(&repo_path)?.ok_or_else(|| {
                CommandError::plain(
                    "No supported Git forge remote (GitHub, GitLab, or Bitbucket) configured",
                )
            })?,
        };
        let resolved_head = match &action {
            crate::github::PrAction::Create { .. } => match head_branch {
                Some(h) if !h.trim().is_empty() => Some(h),
                _ => GitReader::current_branch(&repo_path)?,
            },
            _ => None,
        };

        match target_repo.kind {
            ForgeKind::GitHub => {
                let gh_remote = crate::github::GitHubRepoRef {
                    host: target_repo.host.clone(),
                    owner: target_repo.owner.clone(),
                    name: target_repo.name.clone(),
                };
                let argv =
                    crate::github::pr_action_argv(&gh_remote, &action, resolved_head.as_deref())?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = crate::github::run_pr_action(&repo_path, &argv)?;
                let (parsed_number, parsed_url) = crate::github::parse_pr_url_and_number(&output);
                let number = parsed_number.or(match &action {
                    crate::github::PrAction::Edit { number, .. }
                    | crate::github::PrAction::Review { number, .. }
                    | crate::github::PrAction::Merge { number, .. } => Some(*number),
                    crate::github::PrAction::Create { .. } => None,
                });
                let url = parsed_url
                    .or_else(|| number.map(|n| format!("{}/pull/{n}", target_repo.html_url())));
                Ok(Guarded {
                    policy,
                    output: ForgePrActionResult {
                        number,
                        url,
                        output,
                    },
                })
            }
            ForgeKind::GitLab | ForgeKind::Bitbucket | ForgeKind::Gitea | ForgeKind::Forgejo => {
                let argv = forge_pr_action_argv(&target_repo, &action, resolved_head.as_deref())?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let registry = ForgeRegistry::new();
                let provider = registry.provider(target_repo.kind);
                let output = match &action {
                    crate::github::PrAction::Create {
                        title,
                        body,
                        base,
                        draft,
                    } => {
                        let head = resolved_head.as_deref().ok_or_else(|| {
                            CommandError::plain(
                                "A pull request is opened from a branch; HEAD is detached",
                            )
                        })?;
                        provider.create_pull_request(
                            &target_repo,
                            head,
                            base,
                            title,
                            body,
                            *draft,
                        )?
                    }
                    crate::github::PrAction::Edit { number, base, body } => provider
                        .edit_pull_request(
                            &target_repo,
                            *number,
                            base.as_deref(),
                            body.as_deref(),
                        )?,
                    crate::github::PrAction::Review { .. }
                    | crate::github::PrAction::Merge { .. } => {
                        return Err(CommandError::plain(format!(
                            "{} only supports create and edit through forge PR actions.",
                            target_repo.kind.label()
                        )));
                    }
                };
                Ok(Guarded { policy, output })
            }
        }
    })
    .await
}

/// Reads the current description/body of a pull request or merge request across
/// GitHub, GitLab, and Bitbucket so Pass 2 stack table updates preserve author text.
#[tauri::command(async)]
pub async fn cmd_forge_pr_body(
    repo_path: String,
    repo: Option<crate::github::forge::ForgeRepoRef>,
    number: u64,
) -> Result<String, IpcError> {
    off_thread(move || {
        use crate::github::forge::{discover_forge_remote, ForgeKind, ForgeRegistry};
        if number == 0 {
            return Err(CommandError::plain("Invalid pull request number"));
        }
        let target_repo = match repo {
            Some(r) => r,
            None => discover_forge_remote(&repo_path)?.ok_or_else(|| {
                CommandError::plain(
                    "No supported Git forge remote (GitHub, GitLab, or Bitbucket) configured",
                )
            })?,
        };
        match target_repo.kind {
            ForgeKind::GitHub => {
                crate::github::view_pull_request(&repo_path, number).map(|detail| detail.body)
            }
            ForgeKind::GitLab | ForgeKind::Bitbucket | ForgeKind::Gitea | ForgeKind::Forgejo => {
                ForgeRegistry::new()
                    .provider(target_repo.kind)
                    .get_pull_request_body(&target_repo, number)
            }
        }
    })
    .await
}

/// The repository's Actions workflows (`gh workflow list`). A separate,
/// lazily-loaded command rather than another section of
/// [`cmd_github_context`]: that call already serializes four gh round trips,
/// and the workflows list is only needed on its own panel.
#[tauri::command(async)]
pub async fn cmd_github_workflows(
    repo_path: String,
    remote_name: Option<String>,
) -> crate::github::actions::WorkflowsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::actions::load_workflows_report_for_remote(
            &repo_path,
            remote_name.as_deref(),
        ))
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
    remote_name: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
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
    remote_name: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        if let Ok(named) =
            crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())
        {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let forge_repo = named.repo;
                if run_id == 0 {
                    return Err(CommandError::plain("Pipeline id must be positive"));
                }
                let argv_owned = [
                    "forge".to_string(),
                    forge_repo.kind.as_str().to_string(),
                    "pipeline".to_string(),
                    "retry".to_string(),
                    run_id.to_string(),
                    "--repo".to_string(),
                    format!("{}/{}", forge_repo.host, forge_repo.full_path),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = crate::github::forge::ForgeRegistry::new()
                    .provider(forge_repo.kind)
                    .retry_pipeline(&forge_repo, run_id)?;
                return Ok(Guarded { policy, output });
            }
        }
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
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
    remote_name: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        if let Ok(named) =
            crate::github::forge::resolve_forge_remote(&repo_path, remote_name.as_deref())
        {
            if named.repo.kind != crate::github::forge::ForgeKind::GitHub {
                let forge_repo = named.repo;
                if run_id == 0 {
                    return Err(CommandError::plain("Pipeline id must be positive"));
                }
                let argv_owned = [
                    "forge".to_string(),
                    forge_repo.kind.as_str().to_string(),
                    "pipeline".to_string(),
                    "cancel".to_string(),
                    run_id.to_string(),
                    "--repo".to_string(),
                    format!("{}/{}", forge_repo.host, forge_repo.full_path),
                ];
                let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
                let policy = guard(&repo_path, &refs)?;
                let output = crate::github::forge::ForgeRegistry::new()
                    .provider(forge_repo.kind)
                    .cancel_pipeline(&forge_repo, run_id)?;
                return Ok(Guarded { policy, output });
            }
        }
        let remote = crate::github::resolve_github_remote(&repo_path, remote_name.as_deref())?
            .ok_or_else(|| "No GitHub remote configured".to_string())?
            .github;
        let argv_owned = crate::github::actions::cancel_run_argv(&remote, run_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::actions::cancel_workflow_run(&repo_path, &remote, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Marks a trusted GitHub remote as the repository default by writing
/// `remote.<name>.gh-resolved = base` in local git config, keeping `gh` CLI
/// and GitPulse defaults aligned.
#[tauri::command(async)]
pub async fn cmd_github_set_default_remote(
    repo_path: String,
    remote_name: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (name, commands) =
            crate::github::set_default_github_remote_plan(&repo_path, &remote_name)?;
        let fold = VerdictFold::default();
        for argv in &commands {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            fold.record(guard(&repo_path, &refs)?);
        }
        crate::github::apply_default_github_remote_plan(&repo_path, &commands)?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output: name,
        })
    })
    .await
}

/// Fetches bounded failure logs for one workflow run (`gh run view <id> --log-failed`).
/// Read-only and ungated, like [`cmd_github_pr_view`] and [`cmd_github_pr_diff`].
#[tauri::command(async)]
pub async fn cmd_github_run_failed_log(
    repo_path: String,
    run_id: u64,
) -> Result<crate::github::actions::WorkflowRunLog, IpcError> {
    off_thread(move || crate::github::actions::fetch_run_failed_log(&repo_path, run_id)).await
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn cmd_firebase_rollouts_reuses_cached_cli_probe_across_repeated_polls() {
        let _sidecar = crate::harness::sidecar::test_serial();
        let env_serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo_dir)
            .status_locked()
            .expect("git init");
        assert!(init.success(), "git init must succeed");
        crate::test_support::trust_repo(&repo_dir);

        let log_file = dir.path().join("firebase-invocations.log");
        let stub = dir.path().join("fake-firebase");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = \"--version\" ]; then\n  echo '15.34.2'\n  exit 0\nfi\necho '{{\"status\":\"success\",\"result\":{{\"rollouts\":[]}}}}'\n",
            log_file.display()
        );
        std::fs::write(&stub, script).unwrap();
        let mut perms = std::fs::metadata(&stub).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub, perms).unwrap();

        let _env = crate::test_support::env::bind_env(&env_serial)
            .set("GITPULSE_FIREBASE_BIN", stub.as_os_str());

        let repo_str = repo_dir.to_str().unwrap().to_string();
        let first = tauri::async_runtime::block_on(cmd_firebase_rollouts(
            repo_str.clone(),
            "acme-prod".to_string(),
            "web-backend".to_string(),
        ))
        .expect("first cmd_firebase_rollouts poll must succeed");
        assert!(first.output.checked, "first rollout poll must be checked");

        let second = tauri::async_runtime::block_on(cmd_firebase_rollouts(
            repo_str,
            "acme-prod".to_string(),
            "web-backend".to_string(),
        ))
        .expect("second cmd_firebase_rollouts poll must succeed");
        assert!(second.output.checked, "second rollout poll must be checked");

        let invocations: Vec<String> = std::fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        let version_calls = invocations
            .iter()
            .filter(|line| line.as_str() == "--version")
            .count();
        let rollout_calls = invocations
            .iter()
            .filter(|line| line.contains("apphosting:rollouts:list"))
            .count();
        assert_eq!(
            version_calls, 1,
            "repeated polls must reuse cached CLI probe: {invocations:?}"
        );
        assert_eq!(
            rollout_calls, 2,
            "each poll must still run rollout listing: {invocations:?}"
        );
    }
}
