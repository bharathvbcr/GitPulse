//! GitLab CLI (`glab`) adapter mirroring the `gh` CLI integration in `crate::github`.
//!
//! Every `glab` invocation runs with typed argv vectors (never raw shell strings),
//! explicit host + repository pinning via `-R <host>/<full_path>`, strict command
//! timeouts, and bounded output/error caps. Every mutating action builds its exact
//! argv once (program name `"glab"` included) so the command policy gate (`guard`)
//! judges the exact bytes the executor spawns.

use super::gitlab::{
    map_gitlab_pipeline_status, normalize_gitlab_ci_status, normalize_gitlab_mr_state,
    normalize_gitlab_review_decision,
};
use super::ForgeRepoRef;
use crate::engine::git_cli::validate_repo;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::{
    byte_tail, capture_command, classify_tool_probe, run_command_in, ToolProbe,
};
use crate::github::actions::WorkflowsReport;
use crate::github::{
    bounded_error, outcome, parse_pr_diff, sanitize_gh_body, sanitize_gh_title, validate_gh_body,
    validate_gh_title, validate_issue_payload, GitHubContext, GitHubRunsReport, IssueInfo,
    PrAction, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff, PullRequestInfo,
    WorkflowRunInfo, MAX_GH_ERROR_BYTES, PR_BODY_DISPLAY_BYTES,
};
use crate::ipc_error::CommandError;
use serde::Deserialize;
use std::time::{Duration, Instant};

const GLAB_READ_TIMEOUT: Duration = Duration::from_secs(45);
const GLAB_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(90);
const GLAB_WRITE_TIMEOUT: Duration = Duration::from_secs(120);

pub const GLAB_MR_DISPLAY_LIMIT: usize = 30;
pub const GLAB_ISSUE_DISPLAY_LIMIT: usize = 30;
pub const GLAB_PIPELINE_DISPLAY_LIMIT: usize = 20;

static GLAB_PROBES: crate::tool_capability::BinaryProbeCache<ToolProbe> =
    crate::tool_capability::BinaryProbeCache::new();

const GLAB_NOT_INSTALLED: &str = "GitLab CLI (`glab`) is not installed or not on PATH";

/// Probes `glab --version` with a bounded 10s timeout, cached per resolved binary path
/// when `Present`.
pub(crate) fn probe_glab_cli() -> ToolProbe {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let program = crate::engine::process::resolve_spawn_program_with(
        "glab",
        path.as_deref(),
        home.as_deref(),
    );
    GLAB_PROBES.get_or_probe(&program, || {
        let probe = classify_tool_probe(
            "glab",
            capture_command("glab", &["--version"], None, Duration::from_secs(10), &[]),
        );
        let cacheable = matches!(probe, ToolProbe::Present(_));
        (probe, cacheable)
    })
}

/// Why `glab` could not be used (`None` when `glab` is usable).
pub(crate) fn glab_unavailable_reason(probe: &ToolProbe) -> Option<String> {
    match probe {
        ToolProbe::Present(_) => None,
        ToolProbe::NotFound(_) => Some(GLAB_NOT_INSTALLED.to_string()),
        ToolProbe::FoundButFailed(detail) => Some(format!(
            "GitLab CLI (`glab`) was found but could not be run: {detail}"
        )),
        ToolProbe::NotRun(detail) => Some(format!(
            "GitLab CLI (`glab`) could not be checked: {detail}"
        )),
    }
}

/// Wire `cli_present` for a `glab` probe: false only on confirmed absence.
pub(crate) fn glab_cli_reported_present(probe: &ToolProbe) -> bool {
    !matches!(probe, ToolProbe::NotFound(_))
}

/// Explicit host and repository pinning flags for `glab` (`-R <host>/<full_path>`).
pub fn glab_repo_flags(repo: &ForgeRepoRef) -> Vec<String> {
    vec![
        "-R".to_string(),
        format!("{}/{}", repo.host, repo.full_path),
    ]
}

fn format_glab_error(stderr: &[u8], status_code: i32, host: &str) -> String {
    let raw = byte_tail(stderr, MAX_GH_ERROR_BYTES);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return format!("glab exited {status_code}");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("not logged in")
        || lower.contains("401 unauthorized")
        || lower.contains("invalid token")
        || lower.contains("no token")
        || lower.contains("glab auth login")
    {
        return format!(
            "GitLab CLI (`glab`) is not authenticated for {host}. Run `glab auth login --hostname {host}`."
        );
    }
    bounded_error(trimmed.to_string())
}

fn capture_glab(
    repo: &ForgeRepoRef,
    leading: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, CommandError> {
    let mut args: Vec<String> = leading.iter().map(|s| (*s).to_string()).collect();
    args.extend(glab_repo_flags(repo));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = capture_command("glab", &refs, None, timeout, &[])?;
    if !out.success {
        return Err(format_glab_error(&out.stderr, out.status_code, &repo.host).into());
    }
    Ok(out.stdout)
}

#[derive(Debug, Deserialize)]
struct GlabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GlabPipelineRef {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GlabDiffRefs {
    #[serde(default)]
    head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GlabMrRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GlabUser>,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GlabPipelineRef>,
    #[serde(default)]
    pipeline: Option<GlabPipelineRef>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    approvals_left: Option<u64>,
    #[serde(default)]
    approved_by: Vec<serde_json::Value>,
    #[serde(default)]
    blocking_discussions_resolved: Option<bool>,
    #[serde(default)]
    source_project_id: Option<u64>,
    #[serde(default)]
    target_project_id: Option<u64>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GlabDiffRefs>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    changes_count: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GlabPipelineRaw {
    id: u64,
    #[serde(default)]
    status: String,
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    source: String,
}

#[derive(Debug, Deserialize)]
struct GlabIssueRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GlabUser>,
}

fn is_empty_or_null_json(bytes: &[u8]) -> bool {
    let trimmed = std::str::from_utf8(bytes).unwrap_or("").trim();
    trimmed.is_empty() || trimmed == "null"
}

fn parse_changes_count(val: &Option<serde_json::Value>) -> u64 {
    match val {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => {
            s.trim().trim_end_matches('+').parse::<u64>().unwrap_or(0)
        }
        _ => 0,
    }
}

fn map_gitlab_mergeable(has_conflicts: bool, merge_status: &str, detailed_status: &str) -> String {
    let ms = merge_status.trim().to_ascii_lowercase();
    let ds = detailed_status.trim().to_ascii_lowercase();
    if has_conflicts || ms == "cannot_be_merged" || ds == "conflict" {
        "CONFLICTING".to_string()
    } else if ms == "can_be_merged" || ds == "mergeable" {
        "MERGEABLE".to_string()
    } else {
        "UNKNOWN".to_string()
    }
}

fn map_gitlab_merge_state(has_conflicts: bool, detailed_status: &str) -> String {
    if has_conflicts {
        return "DIRTY".to_string();
    }
    match detailed_status.trim().to_ascii_lowercase().as_str() {
        "mergeable" => "CLEAN".to_string(),
        "conflict" => "DIRTY".to_string(),
        "ci_must_pass"
        | "not_approved"
        | "discussions_not_resolved"
        | "draft_status"
        | "blocked_status" => "BLOCKED".to_string(),
        "need_rebase" => "BEHIND".to_string(),
        "" => String::new(),
        other => other.to_ascii_uppercase(),
    }
}

/// Parses `glab mr list --output json` stdout into normalized [`PullRequestInfo`] items.
pub fn parse_glab_mrs(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<PullRequestInfo>, bool), String> {
    if is_empty_or_null_json(stdout) {
        return Ok((Vec::new(), false));
    }
    let mut raw: Vec<GlabMrRaw> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse glab merge-request list: {e}"))?;
    let truncated = raw.len() > display_limit;
    raw.truncate(display_limit);
    let prs = raw
        .into_iter()
        .map(|mr| {
            let pipeline_status = mr
                .head_pipeline
                .as_ref()
                .or(mr.pipeline.as_ref())
                .map(|p| p.status.as_str());
            let ci_status = normalize_gitlab_ci_status(pipeline_status, &mr.detailed_merge_status);
            let review_decision = normalize_gitlab_review_decision(
                mr.approved,
                mr.approvals_left,
                !mr.approved_by.is_empty(),
                mr.blocking_discussions_resolved,
                &mr.detailed_merge_status,
            );
            let is_cross_repository = match (mr.source_project_id, mr.target_project_id) {
                (Some(src), Some(dst)) => src != dst,
                _ => false,
            };
            PullRequestInfo {
                number: mr.iid,
                title: sanitize_gh_title(&mr.title),
                state: normalize_gitlab_mr_state(&mr.state),
                head_ref: mr.source_branch,
                base_ref: mr.target_branch,
                url: mr.web_url,
                is_draft: mr.draft || mr.work_in_progress,
                ci_status,
                created_at: mr.created_at,
                updated_at: mr.updated_at,
                review_decision,
                first_review_at: String::new(),
                is_cross_repository,
                head_owner: mr.author.map(|u| u.username).unwrap_or_default(),
            }
        })
        .collect();
    Ok((prs, truncated))
}

/// Parses `glab mr view <iid> --output json` stdout into a [`PullRequestDetail`].
pub fn parse_glab_mr_view(stdout: &[u8]) -> Result<PullRequestDetail, String> {
    let mr: GlabMrRaw = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse glab merge-request detail: {e}"))?;
    let clean_body = sanitize_gh_body(&mr.description);
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };
    let head_oid = if !mr.sha.trim().is_empty() {
        mr.sha.trim().to_string()
    } else {
        mr.diff_refs
            .as_ref()
            .map(|r| r.head_sha.trim().to_string())
            .unwrap_or_default()
    };
    let pipeline_status = mr
        .head_pipeline
        .as_ref()
        .or(mr.pipeline.as_ref())
        .map(|p| p.status.as_str());
    let ci_status = normalize_gitlab_ci_status(pipeline_status, &mr.detailed_merge_status);
    let review_decision = normalize_gitlab_review_decision(
        mr.approved,
        mr.approvals_left,
        !mr.approved_by.is_empty(),
        mr.blocking_discussions_resolved,
        &mr.detailed_merge_status,
    );
    Ok(PullRequestDetail {
        number: mr.iid,
        title: sanitize_gh_title(&mr.title),
        state: normalize_gitlab_mr_state(&mr.state),
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        author: mr.author.map(|a| a.username).unwrap_or_default(),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        head_oid,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files: parse_changes_count(&mr.changes_count),
        mergeable: map_gitlab_mergeable(
            mr.has_conflicts,
            &mr.merge_status,
            &mr.detailed_merge_status,
        ),
        merge_state: map_gitlab_merge_state(mr.has_conflicts, &mr.detailed_merge_status),
        review_decision,
        ci_status,
    })
}

/// Parses `glab ci list --output json` stdout into normalized [`WorkflowRunInfo`] items.
pub fn parse_glab_pipelines(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<WorkflowRunInfo>, bool), String> {
    if is_empty_or_null_json(stdout) {
        return Ok((Vec::new(), false));
    }
    let mut raw: Vec<GlabPipelineRaw> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse glab pipeline list: {e}"))?;
    let truncated = raw.len() > display_limit;
    raw.truncate(display_limit);
    let runs = raw
        .into_iter()
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            let classified = outcome::classify(status, conclusion);
            let name = format!("Pipeline #{}", p.id);
            WorkflowRunInfo {
                id: p.id,
                name: name.clone(),
                title: name,
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                head_branch: p.git_ref,
                url: p.web_url,
                created_at: p.created_at.clone(),
                started_at: p.created_at,
                updated_at: p.updated_at,
                head_sha: p.sha,
                event: p.source,
                outcome: classified,
            }
        })
        .collect();
    Ok((runs, truncated))
}

/// Parses `glab issue list --output json` stdout into [`IssueInfo`] items.
pub fn parse_glab_issues(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<IssueInfo>, bool), String> {
    if is_empty_or_null_json(stdout) {
        return Ok((Vec::new(), false));
    }
    let mut raw: Vec<GlabIssueRaw> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse glab issue list: {e}"))?;
    let truncated = raw.len() > display_limit;
    raw.truncate(display_limit);
    let issues = raw
        .into_iter()
        .map(|issue| IssueInfo {
            number: issue.iid,
            title: sanitize_gh_title(&issue.title),
            state: if issue.state.eq_ignore_ascii_case("opened") {
                "OPEN".to_string()
            } else {
                issue.state.to_ascii_uppercase()
            },
            url: issue.web_url,
            labels: issue.labels,
            updated_at: issue.updated_at,
            author: issue.author.map(|u| u.username).unwrap_or_default(),
        })
        .collect();
    Ok((issues, truncated))
}

fn list_merge_requests(repo: &ForgeRepoRef) -> Result<(Vec<PullRequestInfo>, bool), CommandError> {
    let per_page = (GLAB_MR_DISPLAY_LIMIT + 1).to_string();
    let stdout = capture_glab(
        repo,
        &["mr", "list", "--output", "json", "--per-page", &per_page],
        GLAB_READ_TIMEOUT,
    )?;
    parse_glab_mrs(&stdout, GLAB_MR_DISPLAY_LIMIT).map_err(CommandError::from)
}

fn list_issues(repo: &ForgeRepoRef) -> Result<(Vec<IssueInfo>, bool), CommandError> {
    let per_page = (GLAB_ISSUE_DISPLAY_LIMIT + 1).to_string();
    let stdout = capture_glab(
        repo,
        &["issue", "list", "--output", "json", "--per-page", &per_page],
        GLAB_READ_TIMEOUT,
    )?;
    parse_glab_issues(&stdout, GLAB_ISSUE_DISPLAY_LIMIT).map_err(CommandError::from)
}

fn list_pipelines(repo: &ForgeRepoRef) -> Result<(Vec<WorkflowRunInfo>, bool), CommandError> {
    let per_page = (GLAB_PIPELINE_DISPLAY_LIMIT + 1).to_string();
    let stdout = capture_glab(
        repo,
        &["ci", "list", "--output", "json", "--per-page", &per_page],
        GLAB_READ_TIMEOUT,
    )?;
    parse_glab_pipelines(&stdout, GLAB_PIPELINE_DISPLAY_LIMIT).map_err(CommandError::from)
}

/// Loads full GitLab context (open MRs, open issues, recent pipelines) through `glab`.
pub fn load_gitlab_context(repo_path: &str, repo: &ForgeRepoRef) -> GitHubContext {
    let glab = probe_glab_cli();
    let cli_present = glab_cli_reported_present(&glab);
    if let Err(err) = validate_repo(repo_path) {
        return GitHubContext {
            available: false,
            cli_present,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            html_url: repo.html_url(),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: Some(err.into_message()),
            warnings: Vec::new(),
        };
    }

    if let Some(reason) = glab_unavailable_reason(&glab) {
        return GitHubContext {
            available: false,
            cli_present,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            html_url: repo.html_url(),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: Some(reason),
            warnings: Vec::new(),
        };
    }

    let (
        (pull_requests, prs_truncated, prs_error),
        (issues, issues_truncated, issues_error),
        (workflow_runs, runs_truncated, runs_error),
    ) = std::thread::scope(|s| {
        let mr_handle = s.spawn(|| match list_merge_requests(repo) {
            Ok((prs, truncated)) => (prs, truncated, None),
            Err(err) => (Vec::new(), false, Some(err.into_message())),
        });
        let issue_handle = s.spawn(|| match list_issues(repo) {
            Ok((items, truncated)) => (items, truncated, None),
            Err(err) => (Vec::new(), false, Some(err.into_message())),
        });
        let ci_handle = s.spawn(|| match list_pipelines(repo) {
            Ok((runs, truncated)) => (runs, truncated, None),
            Err(err) => (Vec::new(), false, Some(err.into_message())),
        });
        (
            mr_handle.join().unwrap_or_else(|_| {
                (
                    Vec::new(),
                    false,
                    Some("glab mr list worker panicked".into()),
                )
            }),
            issue_handle.join().unwrap_or_else(|_| {
                (
                    Vec::new(),
                    false,
                    Some("glab issue list worker panicked".into()),
                )
            }),
            ci_handle.join().unwrap_or_else(|_| {
                (
                    Vec::new(),
                    false,
                    Some("glab ci list worker panicked".into()),
                )
            }),
        )
    });

    let all_failed = prs_error.is_some() && issues_error.is_some() && runs_error.is_some();
    let top_error = if all_failed {
        prs_error
            .clone()
            .or_else(|| issues_error.clone())
            .or_else(|| runs_error.clone())
    } else {
        None
    };

    let mut warnings = Vec::new();
    if !all_failed {
        if let Some(ref e) = prs_error {
            warnings.push(format!("GitLab merge requests: {e}"));
        }
        if let Some(ref e) = issues_error {
            warnings.push(format!("GitLab issues: {e}"));
        }
        if let Some(ref e) = runs_error {
            warnings.push(format!("GitLab pipelines: {e}"));
        }
    }

    GitHubContext {
        available: !all_failed,
        cli_present,
        host: repo.host.clone(),
        owner: repo.owner.clone(),
        repo: repo.name.clone(),
        html_url: repo.html_url(),
        pull_requests,
        prs_truncated,
        prs_error,
        issues,
        issues_truncated,
        issues_error,
        workflow_runs,
        runs_error,
        runs_truncated,
        releases: Vec::new(),
        releases_truncated: false,
        releases_error: None,
        error: top_error,
        warnings,
    }
}

/// Narrow pipeline listing for the Remote panel's live poll (`cmd_github_runs`).
pub fn load_gitlab_runs_report(repo_path: &str, repo: &ForgeRepoRef) -> GitHubRunsReport {
    let requested_at = Instant::now();
    let glab = probe_glab_cli();
    let cli_present = glab_cli_reported_present(&glab);
    if let Err(err) = validate_repo(repo_path) {
        return GitHubRunsReport {
            available: false,
            checked: false,
            cli_present,
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: Vec::new(),
            truncated: false,
            error: Some(err.into_message()),
            went_red: Vec::new(),
        };
    }
    if let Some(reason) = glab_unavailable_reason(&glab) {
        return GitHubRunsReport {
            available: false,
            checked: false,
            cli_present,
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: Vec::new(),
            truncated: false,
            error: Some(reason),
            went_red: Vec::new(),
        };
    }
    let mut report = match list_pipelines(repo) {
        Ok((runs, truncated)) => GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs,
            truncated,
            error: None,
            went_red: Vec::new(),
        },
        Err(err) => GitHubRunsReport {
            available: false,
            checked: false,
            cli_present: true,
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: Vec::new(),
            truncated: false,
            error: Some(err.into_message()),
            went_red: Vec::new(),
        },
    };
    report.went_red = outcome::went_red(&report, requested_at);
    report
}

/// GitLab uses `.gitlab-ci.yml` pipelines rather than GitHub Actions workflow files.
/// Returns a clean empty report when `glab` is present so the Remote panel does not
/// display a GitHub-specific error alongside GitLab pipelines.
pub fn load_gitlab_workflows_report(_repo: &ForgeRepoRef) -> WorkflowsReport {
    let glab = probe_glab_cli();
    let cli_present = glab_cli_reported_present(&glab);
    WorkflowsReport {
        available: cli_present,
        cli_present,
        workflows: Vec::new(),
        truncated: false,
        error: None,
    }
}

/// Reads one merge request in detail via `glab mr view`. Read-only.
pub fn view_merge_request(
    repo_path: &str,
    repo: &ForgeRepoRef,
    number: u64,
) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid merge request number".into());
    }
    validate_repo(repo_path)?;
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let num_str = number.to_string();
    let stdout = capture_glab(
        repo,
        &["mr", "view", &num_str, "--output", "json"],
        GLAB_READ_TIMEOUT,
    )?;
    parse_glab_mr_view(&stdout).map_err(CommandError::from)
}

/// Fetches the unified diff for one merge request via `glab mr diff`. Read-only.
pub fn fetch_merge_request_diff(
    repo_path: &str,
    repo: &ForgeRepoRef,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid merge request number".into());
    }
    validate_repo(repo_path)?;
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let num_str = number.to_string();
    let stdout = capture_glab(
        repo,
        &["mr", "diff", &num_str, "--color=never"],
        GLAB_READ_TIMEOUT,
    )?;
    let patch = String::from_utf8_lossy(&stdout);
    Ok(parse_pr_diff(number, &patch))
}

/// Exact argv for `glab mr view` used by `pr_worktree.rs`, program name included.
pub fn mr_worktree_view_argv(repo: &ForgeRepoRef, number: u64) -> Vec<String> {
    let mut args = vec![
        "glab".to_string(),
        "mr".to_string(),
        "view".to_string(),
        number.to_string(),
        "--output".to_string(),
        "json".to_string(),
    ];
    args.extend(glab_repo_flags(repo));
    args
}

/// Exact argv for `glab mr checkout`, program name included.
pub fn mr_checkout_argv(repo: &ForgeRepoRef, number: u64) -> Result<Vec<String>, String> {
    if number == 0 {
        return Err("Invalid merge request number".into());
    }
    let mut args = vec![
        "glab".to_string(),
        "mr".to_string(),
        "checkout".to_string(),
        number.to_string(),
    ];
    args.extend(glab_repo_flags(repo));
    Ok(args)
}

pub fn checkout_merge_request(
    repo_path: &str,
    repo: &ForgeRepoRef,
    number: u64,
) -> Result<String, CommandError> {
    let argv = mr_checkout_argv(repo, number)?;
    run_glab_argv_timeout(repo_path, &argv, GLAB_CHECKOUT_TIMEOUT)
}

/// Exact argv vector(s) for a [`PrAction`] against GitLab, program name included.
///
/// Most actions produce a single `glab` command. An `Approve` review with a
/// non-empty comment body produces two commands (`glab mr approve` followed by
/// `glab mr note`), both of which are judged by the policy gate before either runs.
pub fn mr_action_argvs(
    repo: &ForgeRepoRef,
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<Vec<Vec<String>>, CommandError> {
    let repo_flags = glab_repo_flags(repo);
    match action {
        PrAction::Create {
            title,
            body,
            base,
            draft,
        } => {
            validate_gh_title("Merge request", title)?;
            validate_gh_body("Merge request", body)?;
            validate_ref_name(base).map_err(|e| e.wrap(|e| format!("Target branch: {e}")))?;
            let head =
                head_branch.ok_or("A merge request is opened from a branch; HEAD is detached")?;
            validate_ref_name(head).map_err(|e| e.wrap(|e| format!("Source branch: {e}")))?;
            if head == base {
                return Err(format!("The source and target branch are both {head}").into());
            }
            let mut args = vec![
                "glab".to_string(),
                "mr".to_string(),
                "create".to_string(),
                "--title".to_string(),
                title.trim().to_string(),
                "--description".to_string(),
                body.clone(),
                "--target-branch".to_string(),
                base.clone(),
                "--source-branch".to_string(),
                head.to_string(),
                "--yes".to_string(),
            ];
            if *draft {
                args.push("--draft".to_string());
            }
            args.extend(repo_flags);
            Ok(vec![args])
        }
        PrAction::Review {
            number,
            verdict,
            body,
        } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            validate_gh_body("Review", body)?;
            if !matches!(verdict, PrReviewVerdict::Approve) && body.trim().is_empty() {
                return Err("A review that comments or requests changes needs a body".into());
            }
            let mut commands = Vec::new();
            match verdict {
                PrReviewVerdict::Approve => {
                    let mut approve = vec![
                        "glab".to_string(),
                        "mr".to_string(),
                        "approve".to_string(),
                        number.to_string(),
                    ];
                    approve.extend(repo_flags.clone());
                    commands.push(approve);
                    if !body.trim().is_empty() {
                        let mut note = vec![
                            "glab".to_string(),
                            "mr".to_string(),
                            "note".to_string(),
                            number.to_string(),
                            "--message".to_string(),
                            body.clone(),
                        ];
                        note.extend(repo_flags);
                        commands.push(note);
                    }
                }
                PrReviewVerdict::Comment | PrReviewVerdict::RequestChanges => {
                    let mut note = vec![
                        "glab".to_string(),
                        "mr".to_string(),
                        "note".to_string(),
                        number.to_string(),
                        "--message".to_string(),
                        body.clone(),
                    ];
                    note.extend(repo_flags);
                    commands.push(note);
                }
            }
            Ok(commands)
        }
        PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid,
        } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            if !matches!(head_oid.len(), 40 | 64)
                || !head_oid.chars().all(|c| c.is_ascii_hexdigit())
            {
                return Err("Merge needs the head commit the merge request was reviewed at".into());
            }
            let mut args = vec![
                "glab".to_string(),
                "mr".to_string(),
                "merge".to_string(),
                number.to_string(),
                "--yes".to_string(),
                "--sha".to_string(),
                head_oid.clone(),
            ];
            match method {
                PrMergeMethod::Merge => {}
                PrMergeMethod::Squash => args.push("--squash".to_string()),
                PrMergeMethod::Rebase => args.push("--rebase".to_string()),
            }
            if *delete_branch {
                args.push("--remove-source-branch".to_string());
            }
            args.extend(repo_flags);
            Ok(vec![args])
        }
    }
}

/// Exact argv for `glab issue create`, program name included.
pub fn issue_create_argv(
    repo: &ForgeRepoRef,
    title: &str,
    body: &str,
    labels: &[String],
) -> Vec<String> {
    let mut args = vec![
        "glab".to_string(),
        "issue".to_string(),
        "create".to_string(),
        "--title".to_string(),
        title.trim().to_string(),
        "--description".to_string(),
        body.to_string(),
        "--yes".to_string(),
    ];
    for label in labels.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        args.push("--label".to_string());
        args.push(label.to_string());
    }
    args.extend(glab_repo_flags(repo));
    args
}

pub fn create_issue(
    repo_path: &str,
    repo: &ForgeRepoRef,
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<String, CommandError> {
    validate_issue_payload(title, body, labels)?;
    let argv = issue_create_argv(repo, title, body, labels);
    run_glab_argv_timeout(repo_path, &argv, GLAB_CHECKOUT_TIMEOUT)
}

/// Exact argv for `glab ci retry`, program name included.
pub fn ci_retry_argv(repo: &ForgeRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    if run_id == 0 {
        return Err("Invalid pipeline id".into());
    }
    let mut args = vec![
        "glab".to_string(),
        "ci".to_string(),
        "retry".to_string(),
        run_id.to_string(),
    ];
    args.extend(glab_repo_flags(repo));
    Ok(args)
}

pub fn retry_pipeline(
    repo_path: &str,
    repo: &ForgeRepoRef,
    run_id: u64,
) -> Result<String, CommandError> {
    let argv = ci_retry_argv(repo, run_id)?;
    run_glab_argv_timeout(repo_path, &argv, GLAB_WRITE_TIMEOUT)
}

/// Exact argv for `glab ci cancel pipeline`, program name included.
pub fn ci_cancel_argv(repo: &ForgeRepoRef, run_id: u64) -> Result<Vec<String>, String> {
    if run_id == 0 {
        return Err("Invalid pipeline id".into());
    }
    let mut args = vec![
        "glab".to_string(),
        "ci".to_string(),
        "cancel".to_string(),
        "pipeline".to_string(),
        run_id.to_string(),
    ];
    args.extend(glab_repo_flags(repo));
    Ok(args)
}

pub fn cancel_pipeline(
    repo_path: &str,
    repo: &ForgeRepoRef,
    run_id: u64,
) -> Result<String, CommandError> {
    let argv = ci_cancel_argv(repo, run_id)?;
    run_glab_argv_timeout(repo_path, &argv, GLAB_WRITE_TIMEOUT)
}

/// Exact argv for `glab ci run --branch <ref>`, program name included.
pub fn ci_run_argv(repo: &ForgeRepoRef, git_ref: &str) -> Result<Vec<String>, CommandError> {
    validate_ref_name(git_ref)?;
    let mut args = vec![
        "glab".to_string(),
        "ci".to_string(),
        "run".to_string(),
        "--branch".to_string(),
        git_ref.to_string(),
    ];
    args.extend(glab_repo_flags(repo));
    Ok(args)
}

pub fn trigger_pipeline(
    repo_path: &str,
    repo: &ForgeRepoRef,
    git_ref: &str,
) -> Result<String, CommandError> {
    let argv = ci_run_argv(repo, git_ref)?;
    run_glab_argv_timeout(repo_path, &argv, GLAB_WRITE_TIMEOUT)
}

/// Executes a previously judged `glab` argv vector in `repo_path`.
pub fn run_glab_argv(repo_path: &str, argv: &[String]) -> Result<String, CommandError> {
    run_glab_argv_timeout(repo_path, argv, GLAB_WRITE_TIMEOUT)
}

fn run_glab_argv_timeout(
    repo_path: &str,
    argv: &[String],
    timeout: Duration,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("glab") {
        return Err("Not a glab command".into());
    }
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("glab", &refs, timeout, Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::forge::ForgeKind;
    use crate::github::outcome::RunOutcome;

    fn sample_gitlab_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "git.corp.example".to_string(),
            owner: "acme/platform".to_string(),
            name: "core".to_string(),
            full_path: "acme/platform/core".to_string(),
        }
    }

    #[test]
    fn pins_host_and_full_subgroup_path() {
        let repo = sample_gitlab_repo();
        assert_eq!(
            glab_repo_flags(&repo),
            vec!["-R", "git.corp.example/acme/platform/core"]
        );
    }

    #[test]
    fn parses_glab_mrs_with_normalized_ci_and_review_decision() {
        let json = br#"[
            {
                "iid": 12,
                "title": "feat: add glab adapter",
                "state": "opened",
                "source_branch": "feat/glab",
                "target_branch": "main",
                "web_url": "https://git.corp.example/acme/platform/core/-/merge_requests/12",
                "draft": false,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-02T00:00:00Z",
                "author": {"username": "ada"},
                "detailed_merge_status": "discussions_not_resolved",
                "head_pipeline": {"status": "failed"},
                "blocking_discussions_resolved": false,
                "source_project_id": 100,
                "target_project_id": 200
            },
            {
                "iid": 13,
                "title": "fix: pipeline",
                "state": "opened",
                "source_branch": "fix/ci",
                "target_branch": "main",
                "web_url": "https://git.corp.example/acme/platform/core/-/merge_requests/13",
                "draft": true,
                "created_at": "2026-01-03T00:00:00Z",
                "updated_at": "2026-01-04T00:00:00Z",
                "author": {"username": "grace"},
                "detailed_merge_status": "mergeable",
                "head_pipeline": {"status": "success"},
                "approved": true,
                "source_project_id": 200,
                "target_project_id": 200
            }
        ]"#;
        let (mrs, truncated) = parse_glab_mrs(json, 30).unwrap();
        assert!(!truncated);
        assert_eq!(mrs.len(), 2);

        assert_eq!(mrs[0].number, 12);
        assert_eq!(mrs[0].state, "OPEN");
        assert_eq!(mrs[0].ci_status, "failure");
        assert_eq!(mrs[0].review_decision, "CHANGES_REQUESTED");
        assert!(mrs[0].is_cross_repository);

        assert_eq!(mrs[1].number, 13);
        assert!(mrs[1].is_draft);
        assert_eq!(mrs[1].ci_status, "success");
        assert_eq!(mrs[1].review_decision, "APPROVED");
        assert!(!mrs[1].is_cross_repository);
    }

    #[test]
    fn parses_glab_mr_view_detail() {
        let json = br#"{
            "iid": 42,
            "title": "refactor: forge dispatcher",
            "state": "opened",
            "source_branch": "refactor/forge",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": false,
            "author": {"username": "linus"},
            "description": "Adds glab routing.",
            "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "has_conflicts": false,
            "merge_status": "can_be_merged",
            "detailed_merge_status": "not_approved",
            "head_pipeline": {"status": "running"},
            "changes_count": "7"
        }"#;
        let detail = parse_glab_mr_view(json).unwrap();
        assert_eq!(detail.number, 42);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.author, "linus");
        assert_eq!(detail.head_oid, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(detail.changed_files, 7);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.merge_state, "BLOCKED");
        assert_eq!(detail.ci_status, "pending");
        assert_eq!(detail.review_decision, "REVIEW_REQUIRED");
    }

    #[test]
    fn parses_glab_pipelines_and_classifies_outcomes() {
        let json = br#"[
            {
                "id": 901,
                "status": "failed",
                "ref": "main",
                "sha": "deadbeef",
                "web_url": "https://gitlab.com/acme/app/-/pipelines/901",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:02:00Z",
                "source": "push"
            },
            {
                "id": 902,
                "status": "manual",
                "ref": "release",
                "sha": "cafebabe",
                "web_url": "https://gitlab.com/acme/app/-/pipelines/902",
                "created_at": "2026-01-01T00:03:00Z",
                "updated_at": "2026-01-01T00:04:00Z",
                "source": "web"
            }
        ]"#;
        let (runs, truncated) = parse_glab_pipelines(json, 20).unwrap();
        assert!(!truncated);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].outcome, RunOutcome::Failed);
        assert_eq!(runs[1].outcome, RunOutcome::NeedsPerson);
    }

    #[test]
    fn handles_null_json_arrays_as_empty() {
        assert_eq!(parse_glab_mrs(b"null\n", 30).unwrap(), (vec![], false));
        assert_eq!(
            parse_glab_pipelines(b"null\n", 20).unwrap(),
            (vec![], false)
        );
        assert_eq!(parse_glab_issues(b"null\n", 30).unwrap(), (vec![], false));
    }

    #[test]
    fn builds_validated_glab_mutating_argvs() {
        let repo = sample_gitlab_repo();
        let sha = "a".repeat(40);

        let checkout = mr_checkout_argv(&repo, 15).unwrap();
        assert_eq!(
            checkout,
            vec![
                "glab",
                "mr",
                "checkout",
                "15",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );
        assert!(mr_checkout_argv(&repo, 0).is_err());

        let create = mr_action_argvs(
            &repo,
            &PrAction::Create {
                title: "Add feature".into(),
                body: "Details".into(),
                base: "main".into(),
                draft: true,
            },
            Some("feat/x"),
        )
        .unwrap();
        assert_eq!(create.len(), 1);
        assert_eq!(
            create[0],
            vec![
                "glab",
                "mr",
                "create",
                "--title",
                "Add feature",
                "--description",
                "Details",
                "--target-branch",
                "main",
                "--source-branch",
                "feat/x",
                "--yes",
                "--draft",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );

        let approve_with_note = mr_action_argvs(
            &repo,
            &PrAction::Review {
                number: 15,
                verdict: PrReviewVerdict::Approve,
                body: "LGTM".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(approve_with_note.len(), 2);
        assert_eq!(approve_with_note[0][0..4], ["glab", "mr", "approve", "15"]);
        assert_eq!(
            approve_with_note[1][0..6],
            ["glab", "mr", "note", "15", "--message", "LGTM"]
        );

        let merge = mr_action_argvs(
            &repo,
            &PrAction::Merge {
                number: 15,
                method: PrMergeMethod::Squash,
                delete_branch: true,
                head_oid: sha.clone(),
            },
            None,
        )
        .unwrap();
        assert_eq!(
            merge[0],
            vec![
                "glab",
                "mr",
                "merge",
                "15",
                "--yes",
                "--sha",
                &sha,
                "--squash",
                "--remove-source-branch",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );

        let issue = issue_create_argv(&repo, "Bug", "Repro", &["bug".into()]);
        assert_eq!(
            issue,
            vec![
                "glab",
                "issue",
                "create",
                "--title",
                "Bug",
                "--description",
                "Repro",
                "--yes",
                "--label",
                "bug",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );

        let retry = ci_retry_argv(&repo, 99).unwrap();
        assert_eq!(
            retry,
            vec![
                "glab",
                "ci",
                "retry",
                "99",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );

        let cancel = ci_cancel_argv(&repo, 99).unwrap();
        assert_eq!(
            cancel,
            vec![
                "glab",
                "ci",
                "cancel",
                "pipeline",
                "99",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );

        let run = ci_run_argv(&repo, "main").unwrap();
        assert_eq!(
            run,
            vec![
                "glab",
                "ci",
                "run",
                "--branch",
                "main",
                "-R",
                "git.corp.example/acme/platform/core"
            ]
        );
    }
}
