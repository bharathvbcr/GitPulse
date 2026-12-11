use crate::analyzer::deps::severity_rank;
use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::process::{
    build_capture_command, capture_command, capture_command_with_stdin, classify_tool_probe,
    run_command_in, spawn_streaming, CapturedOutput, RunError, ToolProbe,
};
use crate::ipc_error::CommandError;
pub mod actions;
pub mod avatars;
pub mod check_runs;
pub mod ci_watch_playbook;
pub mod diff_cache;
pub mod forge;
pub mod outcome;
pub mod pr_review;
pub mod pr_worktree;
pub mod presence_join;
pub mod snapshot;
pub mod webhook_service;
pub use check_runs::{
    CheckAnnotationLevel, CheckRunAction, CheckRunAnnotation, CheckRunConclusion, CheckRunOutput,
    CheckRunPublisher, CheckRunResponse, CheckRunStatus, CreateCheckRunRequest,
    GitHubCheckRunsClient, InstallationTokenPermissions, UpdateCheckRunRequest,
};
pub use pr_review::{
    fetch_pull_request_review_state, pr_review_mutation_argv, run_pr_review_mutation,
    PendingPullRequestReview, PendingReviewComment, PrReviewMutation, PrReviewMutationResult,
    PullRequestReviewState,
};
/// Used by the crash report's commands, which only the app registers.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) mod upstream;
use outcome::RunOutcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepoRef {
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl GitHubRepoRef {
    pub fn html_url(&self) -> String {
        format!("https://{}/{}/{}", self.host, self.owner, self.name)
    }

    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub is_draft: bool,
    pub ci_status: String,
    /// RFC 3339, as gh emits it. Empty when gh did not supply it.
    pub created_at: String,
    pub updated_at: String,
    /// GitHub's own verdict: APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, or
    /// empty when the API reported none.
    pub review_decision: String,
    /// Earliest submitted review, so the frontend can show time-to-first
    /// review. Empty when nobody has reviewed yet — which is the interesting
    /// case, and must stay distinguishable from "reviewed at time zero".
    pub first_review_at: String,
    /// The head branch lives in a fork. `head_ref` then names a branch of the
    /// contributor's repository, so it must never be matched to a same-named
    /// local branch or to `origin/<head_ref>`.
    #[serde(default)]
    pub is_cross_repository: bool,
    /// Login of the head repository's owner; empty when gh did not say.
    #[serde(default)]
    pub head_owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowRunInfo {
    pub id: u64,
    pub name: String,
    pub title: String,
    pub status: String,
    pub conclusion: String,
    pub head_branch: String,
    pub url: String,
    pub created_at: String,
    /// When the run actually began, which is not when it was created: a run
    /// can sit queued for minutes. Empty while it has not started, and that
    /// emptiness is the only thing separating "queued" from "started at the
    /// epoch" — a duration must never be computed from `created_at`.
    pub started_at: String,
    /// Last time the run changed. For a completed run this is when it
    /// settled, so `updated_at - started_at` is its duration; for a running
    /// one it is merely the last heartbeat and bounds nothing.
    pub updated_at: String,
    /// Commit the run was dispatched against, empty when gh did not report
    /// one. The join key to the local graph, same role as a rollout's commit.
    pub head_sha: String,
    /// What triggered the run (`push`, `pull_request`, `workflow_dispatch`,
    /// …). Empty when unreported; never defaulted to a guess.
    pub event: String,
    /// What `status` and `conclusion` mean, decided once by
    /// [`outcome::classify`]. The renderer reads this and holds no table of its
    /// own; `status` and `conclusion` stay for display words only.
    #[serde(default)]
    pub outcome: RunOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub labels: Vec<String>,
    pub updated_at: String,
    pub author: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueDetail {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub url: String,
    pub labels: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub name: String,
    pub is_draft: bool,
    pub is_prerelease: bool,
    pub is_latest: bool,
    pub published_at: String,
    pub created_at: String,
    pub url: String,
}

/// One discovered trusted GitHub fetch remote for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRemoteOption {
    pub name: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubContext {
    pub available: bool,
    pub cli_present: bool,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    /// Git remote name that produced this context (e.g. `upstream`, `origin`).
    #[serde(default)]
    pub remote_name: String,
    /// All trusted GitHub fetch remotes discovered for this repository.
    #[serde(default)]
    pub remotes: Vec<GitHubRemoteOption>,
    pub pull_requests: Vec<PullRequestInfo>,
    /// True when more open pull requests exist than the display cap kept.
    #[serde(default)]
    pub prs_truncated: bool,
    #[serde(default)]
    pub prs_total_count: Option<u64>,
    #[serde(default)]
    pub prs_has_more: bool,
    #[serde(default)]
    pub prs_next_cursor: Option<String>,
    /// Set when the pull-request listing could not run or be parsed, while the
    /// rest of the context is still usable. An empty `pull_requests` with this
    /// set is "could not check", not "no open pull requests".
    #[serde(default)]
    pub prs_error: Option<String>,
    pub issues: Vec<IssueInfo>,
    pub issues_truncated: bool,
    #[serde(default)]
    pub issues_total_count: Option<u64>,
    #[serde(default)]
    pub issues_has_more: bool,
    #[serde(default)]
    pub issues_next_cursor: Option<String>,
    pub issues_error: Option<String>,
    pub workflow_runs: Vec<WorkflowRunInfo>,
    /// Set when the `gh` workflow-run listing could not run or be parsed,
    /// while the rest of the context is still usable.
    #[serde(default)]
    pub runs_error: Option<String>,
    /// True when more workflow runs exist than the display cap kept.
    #[serde(default)]
    pub runs_truncated: bool,
    #[serde(default)]
    pub runs_total_count: Option<u64>,
    #[serde(default)]
    pub runs_has_more: bool,
    #[serde(default)]
    pub runs_next_cursor: Option<String>,
    #[serde(default)]
    pub releases: Vec<ReleaseInfo>,
    #[serde(default)]
    pub releases_truncated: bool,
    #[serde(default)]
    pub releases_total_count: Option<u64>,
    #[serde(default)]
    pub releases_has_more: bool,
    #[serde(default)]
    pub releases_next_cursor: Option<String>,
    #[serde(default)]
    pub releases_error: Option<String>,
    pub error: Option<String>,
    /// Degradations that did not fail the whole context: a section that could
    /// not be fetched or parsed keeps going with an empty list plus a reason
    /// here, so "no pull requests" never silently doubles as "could not
    /// check". Mirrors the coverage scanner's skip-reason pattern. Absent
    /// from the JSON entirely while empty, so existing TS consumers see no
    /// shape change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Paginated pull-request slice returned by `cmd_github_prs_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullRequestsPage {
    pub items: Vec<PullRequestInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Paginated issue slice returned by `cmd_github_issues_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuesPage {
    pub items: Vec<IssueInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Paginated release slice returned by `cmd_github_releases_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleasesPage {
    pub items: Vec<ReleaseInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Paginated workflow-run slice returned by `cmd_github_runs_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunsPage {
    pub items: Vec<WorkflowRunInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Paginated Dependabot alert slice returned by `cmd_github_dependabot_alerts_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependabotAlertsPage {
    pub items: Vec<DependabotAlertInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Paginated code-scanning alert slice returned by `cmd_github_code_scanning_alerts_page`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeScanningAlertsPage {
    pub items: Vec<CodeScanningAlertInfo>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub warning: Option<String>,
}

/// Just the workflow-run listing, for the live poll.
///
/// [`GitHubContext`] answers the same question, but it costs four `gh` round
/// trips (issues, releases, pull requests, runs) at up to 45s each. A poll
/// that runs every few seconds while a run is in flight must not pay for the
/// three sections it is not watching, so this is the narrow read — one `gh`
/// call, reusing [`list_workflow_runs`] rather than reimplementing it.
///
/// `checked` is the load-bearing field, for the same reason it is on
/// `FirebaseRolloutsReport`: without it, a poll that could not run is
/// indistinguishable from a repository with no runs, and the panel would
/// quietly replace real rows with a clean-looking empty state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRunsReport {
    pub available: bool,
    /// True only when the listing actually ran and parsed. False means every
    /// other field is unknown rather than empty.
    pub checked: bool,
    pub cli_present: bool,
    /// Forge hostname (e.g. `github.com`, `gitlab.com`, `bitbucket.org`).
    /// Defaults to empty for legacy payloads; [`outcome::repository_key_parts`]
    /// normalizes an empty host to `github.com`.
    #[serde(default)]
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub runs: Vec<WorkflowRunInfo>,
    pub truncated: bool,
    #[serde(default)]
    pub total_count: Option<u64>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    pub error: Option<String>,
    /// Runs that finished red (`outcome: failed`) that the panel's own previous
    /// listing of this repository showed in flight, decided by
    /// [`outcome::Observer`] and not by the panel. Empty on the panel's first
    /// look (and after a long gap), when it had seen nothing moving, and
    /// whenever `checked` is false: absent news is not good news, and
    /// `checked` is what says which.
    #[serde(default)]
    pub went_red: Vec<WorkflowRunInfo>,
}

impl GitHubRunsReport {
    /// A report that answers nothing, and says so.
    fn unavailable(cli_present: bool, remote: Option<&GitHubRepoRef>, error: String) -> Self {
        GitHubRunsReport {
            available: false,
            checked: false,
            cli_present,
            host: remote.map(|r| r.host.clone()).unwrap_or_default(),
            owner: remote.map(|r| r.owner.clone()).unwrap_or_default(),
            repo: remote.map(|r| r.name.clone()).unwrap_or_default(),
            runs: Vec::new(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error: Some(error),
            went_red: Vec::new(),
        }
    }
}

/// The workflow-run listing on its own, for the Remote panel's live poll. It
/// folds a checked listing into the shared baseline and fills `went_red` from
/// the panel's own baseline (see `outcome::went_red`).
///
/// Every failure path returns `checked: false` with a reason. A poll that
/// cannot reach `gh` must never look like a poll that found nothing.
pub fn load_workflow_runs_report(repo_path: &str) -> GitHubRunsReport {
    load_workflow_runs_report_for_remote(repo_path, None)
}

pub fn load_workflow_runs_report_for_remote(
    repo_path: &str,
    remote_name: Option<&str>,
) -> GitHubRunsReport {
    let (mut report, requested_at) = fetch_workflow_runs_report(repo_path, remote_name);
    report.went_red = outcome::went_red(&report, requested_at);
    report
}

/// The same listing for the CI watcher. It folds a checked listing into the
/// shared baseline too, but leaves the panel's baseline alone and returns an
/// empty `went_red`: the watcher takes its news from the observer's queue.
pub fn watch_workflow_runs_report(repo_path: &str) -> GitHubRunsReport {
    let (report, requested_at) = fetch_workflow_runs_report(repo_path, None);
    outcome::observe_report(&report, requested_at);
    report
}

/// One listing, not yet folded into any baseline, and when it was asked for.
fn fetch_workflow_runs_report(
    repo_path: &str,
    remote_name: Option<&str>,
) -> (GitHubRunsReport, Instant) {
    // Stamped before the request, so a slow call that lands after a newer one
    // cannot move the baseline backwards (see `outcome::Observer::observe`).
    let requested_at = Instant::now();
    let report = request_workflow_runs_report(repo_path, remote_name);
    (report, requested_at)
}

fn request_workflow_runs_report(repo_path: &str, remote_name: Option<&str>) -> GitHubRunsReport {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match resolve_github_remote(repo_path, remote_name) {
        Ok(Some(named)) => named.github,
        Ok(None) => {
            return GitHubRunsReport::unavailable(
                cli_present,
                None,
                "No GitHub remote configured".to_string(),
            );
        }
        Err(error) => {
            return GitHubRunsReport::unavailable(cli_present, None, error.into_message())
        }
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return GitHubRunsReport::unavailable(cli_present, Some(&remote), reason);
    }
    match list_workflow_runs_page(&remote, None, RUN_DISPLAY_LIMIT) {
        Ok(page) => GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            host: remote.host.clone(),
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            runs: page.items,
            truncated: page.has_more,
            total_count: page.total_count,
            has_more: page.has_more,
            next_cursor: page.next_cursor,
            error: None,
            went_red: Vec::new(),
        },
        Err(error) => GitHubRunsReport::unavailable(true, Some(&remote), error.into_message()),
    }
}

/// Hard byte cap on raw failure logs fetched before playbook sanitization
/// (`extract_framed_log_snippet` enforces the 16 KiB final snippet limit).
const MAX_RAW_FAILED_LOG_BYTES: usize = 256 * 1024;

/// Fetches bounded failed-step logs for a GitHub Actions workflow run via
/// `gh run view <run_id> --log-failed`. Callers must enforce repository trust
/// before invoking this and must sanitize the returned text through
/// [`ci_watch_playbook::extract_framed_log_snippet`].
pub fn fetch_failed_run_log(remote: &GitHubRepoRef, run_id: u64) -> Result<String, CommandError> {
    let id = run_id.to_string();
    let stdout = run_gh(
        remote,
        &["run", "view", &id, "--log-failed"],
        Duration::from_secs(15),
        None,
    )?;
    let slice = if stdout.len() > MAX_RAW_FAILED_LOG_BYTES {
        &stdout[stdout.len() - MAX_RAW_FAILED_LOG_BYTES..]
    } else {
        &stdout[..]
    };
    Ok(String::from_utf8_lossy(slice).into_owned())
}

/// Pull request metadata read by the workbench routine scheduler so GitHub PR
/// triggers can filter by base branch, author, and labels without changing the
/// existing `PullRequestInfo` IPC payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutinePullRequestInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub author: String,
    pub labels: Vec<String>,
    pub updated_at: String,
    pub head_sha: String,
}

/// Bounded open-PR listing for the workbench routine scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRoutinePrsReport {
    pub checked: bool,
    pub owner: String,
    pub repo: String,
    pub pull_requests: Vec<RoutinePullRequestInfo>,
    pub error: Option<String>,
}

impl GitHubRoutinePrsReport {
    fn unavailable(remote: Option<&GitHubRepoRef>, error: String) -> Self {
        Self {
            checked: false,
            owner: remote.map(|r| r.owner.clone()).unwrap_or_default(),
            repo: remote.map(|r| r.name.clone()).unwrap_or_default(),
            pull_requests: Vec::new(),
            error: Some(error),
        }
    }
}

/// Polls open pull requests for a trusted repository using the same bounded
/// `gh` client as `watch_workflow_runs_report`.
pub fn watch_pull_requests_for_routines(repo_path: &str) -> GitHubRoutinePrsReport {
    let gh = probe_gh_cli();
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => {
            return GitHubRoutinePrsReport::unavailable(
                None,
                "No GitHub remote configured".to_string(),
            );
        }
        Err(error) => return GitHubRoutinePrsReport::unavailable(None, error.into_message()),
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return GitHubRoutinePrsReport::unavailable(Some(&remote), reason);
    }
    let fetch_limit = PR_DISPLAY_LIMIT.to_string();
    let stdout = match run_gh(
        &remote,
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            &fetch_limit,
            "--json",
            "number,title,state,headRefName,baseRefName,url,author,labels,updatedAt,headRefOid",
        ],
        Duration::from_secs(45),
        None,
    ) {
        Ok(bytes) => bytes,
        Err(error) => {
            return GitHubRoutinePrsReport::unavailable(Some(&remote), error.into_message())
        }
    };
    #[derive(Deserialize)]
    struct GhActor {
        #[serde(default)]
        login: String,
    }
    #[derive(Deserialize)]
    struct GhLabel {
        #[serde(default)]
        name: String,
    }
    #[derive(Deserialize)]
    struct GhRoutinePr {
        number: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(rename = "headRefName", default)]
        head_ref_name: String,
        #[serde(rename = "baseRefName", default)]
        base_ref_name: String,
        #[serde(default)]
        url: String,
        author: Option<GhActor>,
        #[serde(default)]
        labels: Vec<GhLabel>,
        #[serde(rename = "updatedAt", default)]
        updated_at: String,
        #[serde(rename = "headRefOid", default)]
        head_ref_oid: String,
    }
    let parsed: Vec<GhRoutinePr> = match serde_json::from_slice(&stdout) {
        Ok(items) => items,
        Err(error) => {
            return GitHubRoutinePrsReport::unavailable(
                Some(&remote),
                format!("could not parse gh pull-request output: {error}"),
            );
        }
    };
    let pull_requests = parsed
        .into_iter()
        .map(|pr| RoutinePullRequestInfo {
            number: pr.number,
            title: sanitize_gh_title(&pr.title),
            state: pr.state,
            head_ref: pr.head_ref_name,
            base_ref: pr.base_ref_name,
            url: pr.url,
            author: pr.author.map(|a| a.login).unwrap_or_default(),
            labels: pr
                .labels
                .into_iter()
                .map(|l| l.name)
                .filter(|n| !n.is_empty())
                .collect(),
            updated_at: pr.updated_at,
            head_sha: pr.head_ref_oid,
        })
        .collect();
    GitHubRoutinePrsReport {
        checked: true,
        owner: remote.owner,
        repo: remote.name,
        pull_requests,
        error: None,
    }
}

/// One open Dependabot alert, shaped for the Health view.
///
/// Severities keep GitHub's own vocabulary (`medium`, not npm's `moderate`);
/// the UI normalizes them. Empty strings mean "GitHub published nothing
/// here" (no CVE, no patched version yet, manifest path absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependabotAlertInfo {
    pub number: u64,
    pub package: String,
    pub ecosystem: String,
    pub manifest_path: String,
    pub scope: String,
    pub severity: String,
    pub title: String,
    pub advisory_id: String,
    pub cve_id: String,
    pub vulnerable_range: String,
    pub first_patched: String,
    pub url: String,
    pub created_at: String,
}

/// Why a Dependabot / code-scanning fetch could not run.
///
/// Decided next to HTTP-status parsing so the UI never has to match English
/// fragments of GitHub error prose. `product_disabled` covers "not enabled" /
/// GHAS-off explanations; `forbidden` is a 403 that is not that explanation
/// (typically a missing `security_events` scope).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubUnavailableReason {
    NotGithubRemote,
    CliMissing,
    ProductDisabled,
    Forbidden,
    RateLimited,
    Transport,
    Unknown,
}

/// Result of fetching Dependabot alerts for the opened repository.
///
/// Like [`GitHubContext`], a fetch that could not run is reported as such:
/// `available: false` with an `error` message never masquerades as "no open
/// alerts", which is what an empty `alerts` list means when `available` is
/// true.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependabotReport {
    pub available: bool,
    pub cli_present: bool,
    /// False when no trusted GitHub remote exists; the Health view hides the
    /// Dependabot section entirely for local-only repositories.
    pub is_github_remote: bool,
    pub slug: String,
    pub alerts: Vec<DependabotAlertInfo>,
    pub truncated: bool,
    #[serde(default)]
    pub total_count: Option<u64>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Severity tiers whose alerts are missing from `alerts` because that
    /// tier's request failed or the fetch deadline cut it off. Non-empty means
    /// the list is a lower bound (`truncated` is set too): an absent critical
    /// alert is not a clean bill of health.
    #[serde(default)]
    pub partial_tiers: Vec<String>,
    pub error: Option<String>,
    /// Set when `available` is false. Absent on a successful fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<GithubUnavailableReason>,
}

/// One open GitHub code scanning alert (CodeQL / GHAS), shaped for Health.
///
/// Severities prefer `rule.security_severity_level` (`low`/`medium`/`high`/
/// `critical`) and fall back to CodeQL's `rule.severity` (`note`/`warning`/
/// `error`). Empty strings mean GitHub published nothing for that field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeScanningAlertInfo {
    pub number: u64,
    pub rule_id: String,
    pub rule_name: String,
    pub severity: String,
    pub state: String,
    pub tool: String,
    pub tool_version: String,
    pub title: String,
    pub path: String,
    /// 0 when GitHub omitted `most_recent_instance.location.start_line`.
    pub start_line: u64,
    pub url: String,
    pub dismissed_reason: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Result of fetching code scanning alerts for the opened repository.
///
/// Same fail-closed contract as [`DependabotReport`]: `available: false` with
/// an `error` is "could not check" (no token, 403 GHAS, 404, rate limit),
/// never an empty success.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeScanningReport {
    pub available: bool,
    pub cli_present: bool,
    pub is_github_remote: bool,
    pub slug: String,
    pub alerts: Vec<CodeScanningAlertInfo>,
    pub truncated: bool,
    #[serde(default)]
    pub total_count: Option<u64>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Same contract as [`DependabotReport::partial_tiers`].
    #[serde(default)]
    pub partial_tiers: Vec<String>,
    pub error: Option<String>,
    /// Set when `available` is false. Absent on a successful fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<GithubUnavailableReason>,
}

/// Drops a trailing `.git` the way git itself does: case-insensitively
/// (`Repo.GIT` and `repo.git` both clone into `repo`).
fn trim_git_suffix(path: &str) -> &str {
    crate::fs_entry::strip_suffix_ascii_ci(path, ".git").unwrap_or(path)
}

/// Parses GitHub / GHES clone URLs (HTTPS, SSH, git protocol).
///
/// Scheme matching is case-insensitive (Windows checkouts routinely carry
/// `HTTPS://GITHUB.COM/...`), ports are stripped only where they are legal
/// (`ssh://`/`git://`; a port on an https remote means it is *not* plain
/// github.com and must not be trusted as such), and every surviving
/// component must pass the argv/endpoint-safety rules below.
pub fn parse_github_remote_url(url: &str) -> Option<GitHubRepoRef> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    // scp-like syntax: git@host:path — no scheme, no port slot (the first
    // ':' already separates the path).
    if let Some(rest) = trimmed.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        let path = trim_git_suffix(path.trim_end_matches('/'));
        return split_owner_repo(&format!("{host}/{path}"), false);
    }

    // Scheme forms, matched on the lowercased prefix; ASCII lowercasing
    // preserves byte offsets, so the original text is sliced at the same
    // position to keep the host/path's case intact.
    const SCHEMES: [(&str, bool); 4] = [
        ("ssh://", true),
        ("git://", true),
        ("https://", false),
        ("http://", false),
    ];
    let lower = trimmed.to_ascii_lowercase();
    for (scheme, strip_port) in SCHEMES {
        if lower.starts_with(scheme) {
            let remainder = trim_git_suffix(trimmed[scheme.len()..].trim().trim_end_matches('/'));
            let remainder = remainder.trim_prefix("git@");
            return split_owner_repo(remainder, strip_port);
        }
    }
    None
}

/// Hard upper bound for each parsed remote component (host, owner, name).
///
/// Real hosts and GitHub names are far shorter; this only stops a crafted
/// megabyte-scale URL from flowing whole into endpoints, flags, and the UI.
const MAX_REMOTE_COMPONENT_LEN: usize = 100;

/// A remote component is argv-safe and endpoint-safe: no leading `-` (it
/// would be re-parsed as a flag by `gh`'s CLI — e.g. `--repo -inbox/x`),
/// no whitespace or control characters (they would corrupt argv, endpoint
/// paths, built URLs, and error messages alike), no leftover `:` (a port or
/// junk that survived where none is legal), and bounded length.
fn is_valid_remote_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_REMOTE_COMPONENT_LEN
        && !host.starts_with('-')
        && !host.contains(':')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Owner/name vocabulary: GitHub names are ASCII letters, digits, `.`, `_`
/// and `-`. Anything else cannot appear in a real repository slug, while
/// letting it through would let dot-segments (`..`) bend REST endpoint
/// paths and built release/issue URLs away from the intended repo.
fn is_valid_repo_component(component: &str) -> bool {
    !component.is_empty()
        && component.len() <= MAX_REMOTE_COMPONENT_LEN
        && !component.starts_with('-')
        && !component.starts_with('.')
        && component
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The web/API host behind a clone host. GitHub's SSH-over-HTTPS endpoint
/// (`ssh.github.com:443`, for networks that block port 22) serves the same
/// repositories as `github.com` but has no API or web pages of its own, so
/// leaving it would aim `gh` and built links at a host that answers neither.
fn canonical_remote_host(host: &str) -> String {
    if host.eq_ignore_ascii_case("ssh.github.com") {
        "github.com".to_string()
    } else {
        host.to_string()
    }
}

/// Splits `host[:port]/owner/name` into a [`GitHubRepoRef`]. The port is
/// dropped only when `strip_port` says this URL form may carry one and the
/// suffix is all digits; anything else keeps its `:` and is refused by the
/// host rules, so trust decisions and display always agree with what the
/// user actually configured.
fn split_owner_repo(host_and_path: &str, strip_port: bool) -> Option<GitHubRepoRef> {
    let (raw_host, path) = host_and_path.split_once('/')?;
    // Strip any userinfo, not just a literal "git@". A remote may embed a
    // credential — `https://ghp_TOKEN@github.com/owner/repo` is a common way
    // to configure one — and keeping it in the host put the token into
    // `html_url()`, which is shown in the UI and opened in a browser, and into
    // the `--repo host/owner/name` argument handed to gh, where it would be
    // visible in the process list. The credential is never needed here: the
    // host is only ever used to identify and address the repository.
    let raw_host = raw_host
        .rsplit_once('@')
        .map_or(raw_host, |(_userinfo, h)| h);
    let mut host = raw_host.trim();
    if strip_port {
        if let Some((h, port)) = host.split_once(':') {
            if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                host = h.trim();
            }
        }
    }
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let name = parts.next()?;
    if !(is_valid_remote_host(host)
        && is_valid_repo_component(owner)
        && is_valid_repo_component(name))
    {
        return None;
    }
    Some(GitHubRepoRef {
        host: canonical_remote_host(host),
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

static GH_PROBES: crate::tool_capability::BinaryProbeCache<ToolProbe> =
    crate::tool_capability::BinaryProbeCache::new();

/// Bounded probe for the `gh` CLI.
///
/// A raw `Command::output()` here would block forever on a hung `gh` (a stale
/// credential helper, a stuck network mount, ...) and freeze
/// `cmd_github_context`. Routing through `capture_command` gives the probe the
/// same hard timeout and output caps every other subprocess gets; success is
/// treated as presence.
/// What `gh --version` says about the GitHub CLI. No working directory, so a
/// not-found can only mean the program (see [`is_spawn_not_found`]).
///
/// [`is_spawn_not_found`]: crate::engine::process::is_spawn_not_found
pub(crate) fn probe_gh_cli() -> ToolProbe {
    // Every GitHub call asks this first — the live run poll included — and the
    // answer changes only when the `gh` binary does, so it is kept per binary.
    // Only a `Present` answer is kept: a shed or failed probe is asked again.
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let program =
        crate::engine::process::resolve_spawn_program_with("gh", path.as_deref(), home.as_deref());
    GH_PROBES.get_or_probe(&program, || {
        let probe = classify_tool_probe(
            "gh",
            capture_command("gh", &["--version"], None, Duration::from_secs(10), &[]),
        );
        let cacheable = matches!(probe, ToolProbe::Present(_));
        (probe, cacheable)
    })
}

/// True only when `gh` answered. A probe that hung, failed or never ran is
/// not presence.
pub fn gh_cli_present() -> bool {
    matches!(probe_gh_cli(), ToolProbe::Present(_))
}

const GH_NOT_INSTALLED: &str = "GitHub CLI (`gh`) is not installed or not on PATH";

/// Why GitHub could not be asked, worded from what the probe observed —
/// `None` when `gh` is usable.
///
/// "Not installed" is said only when the OS found no program. A probe shed
/// under load, or one that started and failed, gets its own reason: the
/// Health panel turns the absent case into "install gh", which is wrong
/// advice for someone whose `gh` is on PATH and whose machine was busy.
pub(crate) fn gh_unavailable_reason(probe: &ToolProbe) -> Option<String> {
    match probe {
        ToolProbe::Present(_) => None,
        ToolProbe::NotFound(_) => Some(GH_NOT_INSTALLED.to_string()),
        ToolProbe::FoundButFailed(detail) => Some(format!(
            "GitHub CLI (`gh`) was found but could not be run: {detail}"
        )),
        ToolProbe::NotRun(detail) => {
            Some(format!("GitHub CLI (`gh`) could not be checked: {detail}"))
        }
    }
}

/// The wire `cli_present` for a probe: false only for a confirmed absence,
/// because every surface reads false as "install gh". The reason travels in
/// the report's error beside it.
pub(crate) fn gh_cli_reported_present(probe: &ToolProbe) -> bool {
    !matches!(probe, ToolProbe::NotFound(_))
}

/// Maximum bytes read from `gh`'s `hosts.yml` configuration file.
const MAX_GH_HOSTS_FILE_BYTES: u64 = 256 * 1024;

/// Validates a domain name supplied via `WAYLODE_GITHUB_HOSTS` or `gh`'s `hosts.yml`.
///
/// Rejects empty strings, flag-shaped values, credentials, paths, ports, and
/// malformed labels so untrusted or junk entries never enter host matching.
pub(crate) fn is_valid_extra_github_host(host: &str) -> bool {
    let h = host.trim();
    if !is_valid_remote_host(h)
        || !h.contains('.')
        || h.starts_with('.')
        || h.ends_with('.')
        || h.contains("..")
        || h.contains('/')
        || h.contains('@')
    {
        return false;
    }
    h.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Reads explicitly configured self-hosted GitHub Enterprise domains from
/// `WAYLODE_GITHUB_HOSTS` (comma-separated).
pub fn configured_github_hosts() -> Vec<String> {
    parse_configured_github_hosts(&std::env::var("WAYLODE_GITHUB_HOSTS").unwrap_or_default())
}

/// Pure parser for `WAYLODE_GITHUB_HOSTS` (comma-separated valid domains).
pub fn parse_configured_github_hosts(raw: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for entry in raw.split(',') {
        let normalized = entry.trim().to_ascii_lowercase();
        if is_valid_extra_github_host(&normalized) && !hosts.contains(&normalized) {
            hosts.push(normalized);
        }
    }
    hosts
}

/// Parses top-level host keys from `gh` CLI's `hosts.yml` file.
///
/// `gh auth login` writes each authenticated host as a top-level YAML mapping
/// key (column 0, ending with `:`). Reading the file directly avoids spawning
/// a subprocess on every panel load while staying in sync with `gh auth`.
pub fn parse_gh_hosts_yml(contents: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw_line in contents.lines() {
        // Only top-level YAML keys (no leading whitespace, not comments/list items).
        if raw_line.is_empty()
            || raw_line.starts_with(|c: char| c.is_whitespace() || c == '#' || c == '-')
        {
            continue;
        }
        let Some((key_part, _rest)) = raw_line.split_once(':') else {
            continue;
        };
        let key = key_part
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim()
            .to_ascii_lowercase();
        if is_valid_extra_github_host(&key) && !hosts.contains(&key) {
            hosts.push(key);
        }
    }
    hosts
}

/// Locates `gh`'s `hosts.yml` following `gh` CLI's own config directory rules:
/// `GH_CONFIG_DIR`, then `XDG_CONFIG_HOME/gh`, then platform default.
fn gh_hosts_yml_path() -> Option<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("GH_CONFIG_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(std::path::PathBuf::from(trimmed).join("hosts.yml"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(
                std::path::PathBuf::from(trimmed)
                    .join("gh")
                    .join("hosts.yml"),
            );
        }
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        let trimmed = appdata.trim();
        if !trimmed.is_empty() {
            let candidate = std::path::PathBuf::from(trimmed)
                .join("GitHub CLI")
                .join("hosts.yml");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    if home.is_empty() {
        return None;
    }
    Some(
        std::path::PathBuf::from(home)
            .join(".config")
            .join("gh")
            .join("hosts.yml"),
    )
}

/// Reads authenticated GitHub hosts from the local `gh` `hosts.yml` file.
pub fn gh_authenticated_hosts() -> Vec<String> {
    let Some(path) = gh_hosts_yml_path() else {
        return Vec::new();
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_GH_HOSTS_FILE_BYTES {
        return Vec::new();
    }
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_gh_hosts_yml(&contents)
}

/// All extra trusted GitHub Enterprise hosts from `gh` authentication state
/// and `WAYLODE_GITHUB_HOSTS`.
pub fn trusted_github_hosts() -> Vec<String> {
    let mut hosts = gh_authenticated_hosts();
    for host in configured_github_hosts() {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// True for built-in GitHub-served hosts: `github.com`, `*.github.com`, and `*.ghe.com`.
pub fn is_builtin_github_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "github.com" || h.ends_with(".github.com") || h.ends_with(".ghe.com")
}

/// True for built-in GitHub hosts or an exact case-insensitive match against
/// `extra_hosts` (authenticated `gh` hosts or `WAYLODE_GITHUB_HOSTS`).
///
/// Lookalike domains such as `notgithub.com` or `github.com.evil.io` never
/// match unless explicitly present in `extra_hosts`.
pub fn is_github_host_with_extra(host: &str, extra_hosts: &[String]) -> bool {
    if is_builtin_github_host(host) {
        return true;
    }
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() || !is_valid_extra_github_host(&h) {
        return false;
    }
    extra_hosts
        .iter()
        .any(|extra| is_valid_extra_github_host(extra) && extra.trim().eq_ignore_ascii_case(&h))
}

/// True for hosts GitHub serves (`github.com`, `*.github.com`, `*.ghe.com`) as
/// well as hosts authenticated in `gh`'s `hosts.yml` or configured in
/// `WAYLODE_GITHUB_HOSTS`.
///
/// Suffix-based for built-in hosts and exact-match for configured hosts so
/// lookalikes such as `notgithub.com` and `github.com.evil.io` stay rejected.
pub fn is_github_host(host: &str) -> bool {
    if is_builtin_github_host(host) {
        return true;
    }
    let extra = trusted_github_hosts();
    is_github_host_with_extra(host, &extra)
}

/// The value of gh's `-R, --repo [HOST/]OWNER/REPO` flag for this remote.
///
/// The host prefix is how gh selects a non-github.com instance for the
/// repo-context subcommands (`gh help environment`: `GH_REPO` takes the same
/// `[HOST/]OWNER/REPO` form; there is no `--hostname` flag on `pr`, `issue`,
/// `run` or `release`). On github.com it is omitted so the line stays exactly
/// as documented.
pub fn gh_repo_flag_value(remote: &GitHubRepoRef) -> String {
    if remote.host.eq_ignore_ascii_case("github.com") {
        remote.slug()
    } else {
        format!("{}/{}/{}", remote.host, remote.owner, remote.name)
    }
}

/// `gh` flags that pin a call to this remote. The one owner of repo pinning
/// for the repo-context subcommands (`pr`, `issue`, `run`, `release`,
/// `workflow`): it carries the host inside `--repo` and never a `--hostname`.
///
/// `gh api` has no `--repo` flag and fails outright when given one; use
/// [`api_host_flags`] there instead — the REST endpoint path already scopes
/// the request to the repository.
pub fn gh_repo_flags(remote: &GitHubRepoRef) -> Vec<String> {
    vec!["--repo".to_string(), gh_repo_flag_value(remote)]
}

/// A GitHub fetch remote and the git remote name `git fetch` must use.
///
/// The name is what carries the user's credentials and `insteadOf` rules.
/// Fetching the URL directly would drop both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedGitHubRemote {
    pub name: String,
    pub github: GitHubRepoRef,
}

/// All discovered trusted GitHub remotes for a repository alongside the
/// resolved default remote name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredGitHubRemotes {
    pub remotes: Vec<NamedGitHubRemote>,
    pub default_remote: Option<String>,
}

impl DiscoveredGitHubRemotes {
    pub fn remote_options(&self) -> Vec<GitHubRemoteOption> {
        self.remotes
            .iter()
            .map(|r| GitHubRemoteOption {
                name: r.name.clone(),
                host: r.github.host.clone(),
                owner: r.github.owner.clone(),
                repo: r.github.name.clone(),
                html_url: r.github.html_url(),
                is_default: self.default_remote.as_deref() == Some(r.name.as_str()),
            })
            .collect()
    }

    pub fn select(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<NamedGitHubRemote>, CommandError> {
        if let Some(raw) = requested {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return self
                    .remotes
                    .iter()
                    .find(|r| r.name == trimmed)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| {
                        CommandError::plain(format!(
                            "Remote '{trimmed}' is not a configured GitHub remote"
                        ))
                    });
            }
        }
        Ok(self
            .default_remote
            .as_deref()
            .and_then(|name| self.remotes.iter().find(|r| r.name == name).cloned())
            .or_else(|| self.remotes.first().cloned()))
    }
}

/// Enumerates every trusted GitHub `(fetch)` remote from `git remote -v` output.
///
/// Only **fetch** URLs are eligible. `remote -v` lists every remote twice —
/// a fetch line and a push line, told apart by the trailing `(fetch)` /
/// `(push)` marker — and `(push)` URLs are always ignored.
pub fn list_named_github_remotes_with_extra(
    remote_v_output: &str,
    extra_hosts: &[String],
) -> Vec<NamedGitHubRemote> {
    let mut remotes: Vec<NamedGitHubRemote> = Vec::new();
    for line in remote_v_output.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(url) = parts.next() else {
            continue;
        };
        // The marker decides eligibility; its absence reads as a fetch line
        // (every git release prints it, but be liberal about bare output).
        if matches!(parts.next(), Some("(push)")) {
            continue;
        }
        if remotes.iter().any(|existing| existing.name == name) {
            continue;
        }
        if let Some(parsed) = parse_github_remote_url(url) {
            if is_github_host_with_extra(&parsed.host, extra_hosts) {
                remotes.push(NamedGitHubRemote {
                    name: name.to_string(),
                    github: parsed,
                });
            }
        }
    }
    remotes
}

/// Enumerates every trusted GitHub `(fetch)` remote using the environment's
/// trusted GitHub hosts (`github.com`, `*.github.com`, `*.ghe.com`, `gh`
/// `hosts.yml`, and `WAYLODE_GITHUB_HOSTS`).
pub fn list_named_github_remotes(remote_v_output: &str) -> Vec<NamedGitHubRemote> {
    let extra = trusted_github_hosts();
    list_named_github_remotes_with_extra(remote_v_output, &extra)
}

/// Selects the default remote from a list of trusted remotes using
/// deterministic precedence:
/// 1. First remote marked `remote.<name>.gh-resolved = base` in git config
/// 2. `upstream`
/// 3. `origin`
/// 4. First listed trusted fetch remote
pub fn select_named_github_remote(
    remotes: &[NamedGitHubRemote],
    gh_resolved_bases: &[String],
) -> Option<NamedGitHubRemote> {
    for base_name in gh_resolved_bases {
        if let Some(found) = remotes.iter().find(|r| r.name == *base_name) {
            return Some(found.clone());
        }
    }
    if let Some(upstream) = remotes.iter().find(|r| r.name == "upstream") {
        return Some(upstream.clone());
    }
    if let Some(origin) = remotes.iter().find(|r| r.name == "origin") {
        return Some(origin.clone());
    }
    remotes.first().cloned()
}

/// Parses `git config --local --get-regexp '^remote\..*\.gh-resolved$'` output
/// and returns every remote name whose `gh-resolved` value is `base`.
pub fn parse_gh_resolved_bases(config_output: &str) -> Vec<String> {
    let mut bases = Vec::new();
    for line in config_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, |c: char| c.is_whitespace());
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next() else {
            continue;
        };
        if !value.trim().eq_ignore_ascii_case("base") {
            continue;
        }
        if let Some(name) = key
            .strip_prefix("remote.")
            .and_then(|rest| rest.strip_suffix(".gh-resolved"))
        {
            if !name.is_empty() && !bases.iter().any(|existing| existing == name) {
                bases.push(name.to_string());
            }
        }
    }
    bases
}

/// Reads every remote name in `repo` that has `remote.<name>.gh-resolved = base`
/// in local git config. Missing keys return an empty list.
pub(crate) fn read_gh_resolved_bases(repo: &Path) -> Vec<String> {
    match git_text(
        repo,
        &[
            "config",
            "--local",
            "--get-regexp",
            r"^remote\..*\.gh-resolved$",
        ],
    ) {
        Ok(stdout) => parse_gh_resolved_bases(&stdout),
        Err(_) => Vec::new(),
    }
}

/// Selects the default trusted GitHub remote from `git remote -v` output,
/// keeping the git remote name beside the parsed repository.
///
/// Only **fetch** URLs are eligible. Precedence without git config context is:
/// `upstream`, then `origin`, then the first listed trusted fetch remote.
pub fn pick_named_github_remote(remote_v_output: &str) -> Option<NamedGitHubRemote> {
    let remotes = list_named_github_remotes(remote_v_output);
    select_named_github_remote(&remotes, &[])
}

/// Selects the trusted GitHub remote from `git remote -v` output.
///
/// See [`pick_named_github_remote`] for which line wins. Callers that also
/// fetch use the named form so the remote name, not the raw URL, is what git
/// receives.
pub fn pick_github_remote(remote_v_output: &str) -> Option<GitHubRepoRef> {
    pick_named_github_remote(remote_v_output).map(|named| named.github)
}

/// Discovers all trusted GitHub fetch remotes and the default remote for `repo_path`.
pub fn discover_github_remotes(repo_path: &str) -> Result<DiscoveredGitHubRemotes, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let remotes = list_named_github_remotes(&stdout);
    let gh_resolved_bases = read_gh_resolved_bases(&repo);
    let default_remote =
        select_named_github_remote(&remotes, &gh_resolved_bases).map(|named| named.name);
    Ok(DiscoveredGitHubRemotes {
        remotes,
        default_remote,
    })
}

/// Resolves either the requested `remote_name` (validated against the trusted
/// fetch list) or the default trusted GitHub remote for `repo_path`.
pub fn resolve_github_remote(
    repo_path: &str,
    remote_name: Option<&str>,
) -> Result<Option<NamedGitHubRemote>, CommandError> {
    let discovered = discover_github_remotes(repo_path)?;
    discovered.select(remote_name)
}

pub fn discover_github_remote(repo_path: &str) -> Result<Option<GitHubRepoRef>, CommandError> {
    Ok(resolve_github_remote(repo_path, None)?.map(|named| named.github))
}

/// Validates a remote name and builds the exact `git config --local` argv lines
/// needed to mark it as the repository's `gh-resolved = base` default remote.
pub fn set_default_github_remote_plan(
    repo_path: &str,
    remote_name: &str,
) -> Result<(String, Vec<Vec<String>>), CommandError> {
    let trimmed = remote_name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(CommandError::plain("Invalid remote name"));
    }
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let remotes = list_named_github_remotes(&stdout);
    if !remotes.iter().any(|r| r.name == trimmed) {
        return Err(CommandError::plain(format!(
            "Remote '{trimmed}' is not a configured GitHub remote"
        )));
    }
    let existing_bases = read_gh_resolved_bases(&repo);
    let mut commands: Vec<Vec<String>> = Vec::new();
    for other in existing_bases {
        if other != trimmed {
            commands.push(vec![
                "git".to_string(),
                "config".to_string(),
                "--local".to_string(),
                "--unset".to_string(),
                format!("remote.{other}.gh-resolved"),
            ]);
        }
    }
    commands.push(vec![
        "git".to_string(),
        "config".to_string(),
        "--local".to_string(),
        format!("remote.{trimmed}.gh-resolved"),
        "base".to_string(),
    ]);
    Ok((trimmed.to_string(), commands))
}

/// Applies the `git config --local` lines produced by [`set_default_github_remote_plan`].
pub fn apply_default_github_remote_plan(
    repo_path: &str,
    commands: &[Vec<String>],
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    for argv in commands {
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        git_text(&repo, &args)?;
    }
    Ok(())
}

/// The `gh` CLI JSON row the test-only list parser reads; live lists come
/// from the GraphQL connections.
#[cfg(test)]
#[derive(Debug, Deserialize)]
struct GhPullRequest {
    number: u64,
    title: String,
    state: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "baseRefName")]
    base_ref_name: String,
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<serde_json::Value>,
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner", default)]
    head_repository_owner: Option<GhOwner>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "reviewDecision", default)]
    review_decision: Option<String>,
    #[serde(default)]
    reviews: Option<Vec<GhReview>>,
}

#[cfg(test)]
#[derive(Debug, Deserialize)]
struct GhOwner {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GhReview {
    #[serde(rename = "submittedAt", default)]
    submitted_at: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

/// Earliest submitted review timestamp, or empty when there is none.
///
/// RFC 3339 timestamps from one source sort correctly as strings, so this
/// avoids pulling in date parsing for a comparison. PENDING reviews are
/// excluded: they have not been submitted, and counting one as a review would
/// report a PR as reviewed when nobody has looked at it.
fn earliest_review(reviews: &Option<Vec<GhReview>>) -> String {
    let Some(reviews) = reviews else {
        return String::new();
    };
    reviews
        .iter()
        .filter(|review| {
            !review
                .state
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("PENDING"))
        })
        .filter_map(|review| review.submitted_at.as_deref())
        .filter(|submitted| !submitted.is_empty())
        .min()
        .unwrap_or_default()
        .to_string()
}

/// GitHub's check/conclusion vocabulary that means the pipeline is broken.
/// `TIMED_OUT`, `ACTION_REQUIRED`, `STARTUP_FAILURE` and `STALE` contain no
/// "FAIL" substring yet are genuine failures; rendering them green used to
/// tell the user a timed-out pipeline was healthy.
fn check_state_is_failure(state: &str) -> bool {
    matches!(
        state,
        "FAILURE"
            | "ERROR"
            | "CANCELLED"
            | "TIMED_OUT"
            | "ACTION_REQUIRED"
            | "STARTUP_FAILURE"
            | "STALE"
    )
}

/// States that mean work is still in flight.
fn check_state_is_pending(state: &str) -> bool {
    matches!(
        state,
        "PENDING" | "IN_PROGRESS" | "QUEUED" | "EXPECTED" | "WAITING"
    )
}

/// Extracts `(run_id, job_id)` from a GitHub Actions details URL such as
/// `https://github.com/owner/repo/actions/runs/12345/job/67890` (including
/// GHES hosts). Zero or non-numeric segments are ignored so fabricated ids
/// never reach `gh run view`.
pub fn parse_actions_ids_from_url(url: &str) -> (Option<u64>, Option<u64>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let segments: Vec<&str> = without_query.split('/').collect();
    let mut run_id: Option<u64> = None;
    let mut job_id: Option<u64> = None;
    for (idx, seg) in segments.iter().enumerate() {
        if *seg == "runs" && idx > 0 && segments[idx - 1] == "actions" {
            if let Some(raw) = segments.get(idx + 1) {
                if let Ok(id) = raw.parse::<u64>() {
                    if id > 0 {
                        run_id = Some(id);
                    }
                }
            }
        } else if (*seg == "job" || *seg == "jobs") && run_id.is_some() {
            if let Some(raw) = segments.get(idx + 1) {
                if let Ok(id) = raw.parse::<u64>() {
                    if id > 0 {
                        job_id = Some(id);
                    }
                }
            }
        }
    }
    (run_id, job_id)
}

fn summarize_checks(value: &Option<serde_json::Value>) -> String {
    let Some(v) = value else {
        return "unknown".into();
    };
    let checks = match v {
        serde_json::Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };
    if checks.is_empty() {
        return "none".into();
    }
    let mut pending = false;
    let mut failed = false;
    let mut unknown = false;
    for check in &checks {
        let state = check
            .get("state")
            .or_else(|| check.get("conclusion"))
            .or_else(|| check.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        if state.is_empty() {
            // An entry with no readable state is a check we could not run
            // our logic on — it must never count as a pass.
            unknown = true;
        } else if check_state_is_failure(&state) {
            failed = true;
        } else if check_state_is_pending(&state) {
            pending = true;
        }
        // SUCCESS / NEUTRAL / SKIPPED / COMPLETED fall through as passing:
        // a rollup of only those genuinely has nothing red or in flight.
    }
    if failed {
        "failure".into()
    } else if pending {
        "pending".into()
    } else if unknown {
        "unknown".into()
    } else {
        "success".into()
    }
}

fn gh_argv(remote: &GitHubRepoRef, leading: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = leading.iter().map(|s| (*s).to_string()).collect();
    args.extend(gh_repo_flags(remote));
    args
}

/// Upper bound for error text surfaced from a `gh` invocation (stderr,
/// API messages). The engine's drain caps already bound these at megabytes;
/// this keeps what flows into reports, warnings, and the UI at display size.
pub(crate) const MAX_GH_ERROR_BYTES: usize = 4 * 1024;

/// Keeps the tail of an oversized error message, cut on a char boundary.
fn bounded_error(message: String) -> String {
    if message.len() <= MAX_GH_ERROR_BYTES {
        return message;
    }
    crate::engine::process::byte_tail(message.as_bytes(), MAX_GH_ERROR_BYTES)
}

fn run_gh(
    remote: &GitHubRepoRef,
    leading: &[&str],
    timeout: Duration,
    cwd: Option<&Path>,
) -> Result<Vec<u8>, CommandError> {
    let args = gh_argv(remote, leading);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_command_in("gh", &refs, timeout, cwd).map_err(|e| e.wrap(|e| bounded_error(e.to_string())))
}

#[derive(Debug, Deserialize)]
struct GhLabel {
    name: String,
}

#[derive(Debug, Deserialize)]
struct GhAuthor {
    login: String,
}

/// The `gh` CLI JSON row the test-only list parser reads; live lists come
/// from the GraphQL connections.
#[cfg(test)]
#[derive(Debug, Deserialize)]
struct GhIssue {
    number: u64,
    title: String,
    state: String,
    url: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    author: Option<GhAuthor>,
}

/// Maximum page size allowed by any remote pagination command.
pub const MAX_PAGE_SIZE: usize = 100;
const ISSUE_DISPLAY_LIMIT: usize = 50;
const MAX_CURSOR_LEN: usize = 512;

/// Clamps an optional page size to `1..=MAX_PAGE_SIZE`, falling back to `default`.
pub(crate) fn bound_page_size(page_size: Option<usize>, default: usize) -> usize {
    page_size.unwrap_or(default).clamp(1, MAX_PAGE_SIZE)
}

/// Validates an opaque pagination cursor before forwarding it to `gh`.
pub(crate) fn validate_pagination_cursor(cursor: &str) -> Result<&str, CommandError> {
    let trimmed = cursor.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CURSOR_LEN {
        return Err(CommandError::from(
            "Pagination cursor must be between 1 and 512 characters",
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CommandError::from(
            "Pagination cursor contains invalid control characters",
        ));
    }
    Ok(trimmed)
}

/// Generic internal page envelope for GraphQL/REST listings.
#[derive(Debug, Clone)]
pub(crate) struct PaginatedSlice<T> {
    pub items: Vec<T>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub warning: Option<String>,
}

impl<T> PaginatedSlice<T> {
    fn empty() -> Self {
        Self {
            items: Vec::new(),
            total_count: None,
            has_more: false,
            next_cursor: None,
            warning: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlError {
    #[serde(default)]
    message: String,
    #[serde(default)]
    path: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct GqlEnvelope {
    #[serde(default)]
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

/// True when a GraphQL error indicates an unsupported schema field (common on
/// older GitHub Enterprise Server releases) or an expired/invalid cursor.
fn is_ghes_field_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("doesn't exist on type")
        || lower.contains("field '")
        || lower.contains("unknown field")
        || lower.contains("cannot query field")
}

fn is_expired_cursor_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("cursor")
        || lower.contains("invalid after")
        || lower.contains("could not resolve cursor")
}

fn format_graphql_cursor_warning(message: &str) -> String {
    if is_expired_cursor_error(message) {
        format!("Pagination cursor expired or became invalid ({message}). Refresh from page 1 to reload.")
    } else if is_ghes_field_error(message) {
        format!("Remote GitHub host rejected a GraphQL field ({message}). Loaded with reduced metadata; refresh from page 1 if needed.")
    } else {
        message.to_string()
    }
}

const GQL_ISSUES_FIELDS: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { number title state url updatedAt author { login } labels(first: 20) { nodes { name } } }";
const GQL_PRS_FIELDS_FULL: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { number title state headRefName baseRefName url isDraft createdAt updatedAt reviewDecision isCrossRepository headRepositoryOwner { login } reviews(first: 20) { nodes { submittedAt state } } commits(last: 1) { nodes { commit { statusCheckRollup { state contexts(first: 20) { nodes { ... on CheckRun { conclusion status } ... on StatusContext { state } } } } } } } }";
const GQL_PRS_FIELDS_COMPAT: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { number title state headRefName baseRefName url isDraft createdAt updatedAt reviewDecision reviews(first: 20) { nodes { submittedAt state } } }";
const GQL_RELEASES_FIELDS_FULL: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { tagName name isDraft isPrerelease isLatest publishedAt createdAt url }";
const GQL_RELEASES_FIELDS_COMPAT: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { tagName name isDraft isPrerelease publishedAt createdAt url }";

fn build_single_section_graphql_query(
    field_expr: &str,
    selection: &str,
    has_after: bool,
) -> String {
    if has_after {
        format!(
            "query($owner: String!, $name: String!, $after: String) {{ repository(owner: $owner, name: $name) {{ {field_expr} {{ {selection} }} }} }}"
        )
    } else {
        format!(
            "query($owner: String!, $name: String!) {{ repository(owner: $owner, name: $name) {{ {field_expr} {{ {selection} }} }} }}"
        )
    }
}

fn build_context_bundle_graphql_query(
    pr_limit: usize,
    issue_limit: usize,
    release_limit: usize,
    compat: bool,
) -> String {
    let pr_fields = if compat {
        GQL_PRS_FIELDS_COMPAT
    } else {
        GQL_PRS_FIELDS_FULL
    };
    let release_fields = if compat {
        GQL_RELEASES_FIELDS_COMPAT
    } else {
        GQL_RELEASES_FIELDS_FULL
    };
    format!(
        "query($owner: String!, $name: String!) {{ \
           repository(owner: $owner, name: $name) {{ \
             pullRequests(states: OPEN, first: {pr_limit}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ {pr_fields} }} \
             issues(states: OPEN, first: {issue_limit}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ {GQL_ISSUES_FIELDS} }} \
             releases(first: {release_limit}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ {release_fields} }} \
           }} \
         }}"
    )
}

fn extract_graphql_connection<'a>(
    stdout: &'a [u8],
    section: &str,
) -> Result<(Option<Value>, Vec<String>), String> {
    let envelope: GqlEnvelope = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid GraphQL {section} data: {error}"))?;
    let errors: Vec<String> = envelope
        .errors
        .into_iter()
        .filter(|e| !e.message.trim().is_empty())
        .map(|e| e.message)
        .collect();
    let conn = envelope
        .data
        .as_ref()
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get(section))
        .filter(|v| !v.is_null())
        .cloned();
    Ok((conn, errors))
}

fn parse_graphql_issues_connection(conn: &Value) -> Result<PaginatedSlice<IssueInfo>, String> {
    let total_count = conn.get("totalCount").and_then(Value::as_u64);
    let page_info: Option<GqlPageInfo> = conn
        .get("pageInfo")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok());
    let nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("GraphQL issues connection missing nodes array")?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let number = node.get("number").and_then(Value::as_u64).unwrap_or(0);
        let title = sanitize_gh_title(node.get("title").and_then(Value::as_str).unwrap_or(""));
        let state = node
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("OPEN")
            .to_string();
        let url = node
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let updated_at = node
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let author = node
            .get("author")
            .and_then(|a| a.get("login"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let labels = node
            .get("labels")
            .and_then(|l| l.get("nodes"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|l| l.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        items.push(IssueInfo {
            number,
            title,
            state,
            url,
            labels,
            updated_at,
            author,
        });
    }
    let has_more = page_info.as_ref().is_some_and(|p| p.has_next_page);
    let next_cursor = if has_more {
        page_info
            .and_then(|p| p.end_cursor)
            .filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(PaginatedSlice {
        items,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

fn summarize_graphql_pr_ci(node: &Value) -> String {
    let rollup = node
        .get("commits")
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.last())
        .and_then(|n| n.get("commit"))
        .and_then(|c| c.get("statusCheckRollup"));
    let Some(rollup) = rollup else {
        return "unknown".into();
    };
    if rollup.is_null() {
        return "none".into();
    }
    if let Some(contexts) = rollup
        .get("contexts")
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    {
        if !contexts.is_empty() {
            return summarize_checks(&Some(Value::Array(contexts.clone())));
        }
    }
    match rollup
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase()
        .as_str()
    {
        "SUCCESS" => "success".into(),
        "FAILURE" | "ERROR" => "failure".into(),
        "PENDING" | "EXPECTED" => "pending".into(),
        "" => "none".into(),
        _ => "unknown".into(),
    }
}

fn parse_graphql_prs_connection(conn: &Value) -> Result<PaginatedSlice<PullRequestInfo>, String> {
    let total_count = conn.get("totalCount").and_then(Value::as_u64);
    let page_info: Option<GqlPageInfo> = conn
        .get("pageInfo")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok());
    let nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("GraphQL pullRequests connection missing nodes array")?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let reviews: Option<Vec<GhReview>> = node
            .get("reviews")
            .and_then(|r| r.get("nodes"))
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok());
        items.push(PullRequestInfo {
            number: node.get("number").and_then(Value::as_u64).unwrap_or(0),
            title: sanitize_gh_title(node.get("title").and_then(Value::as_str).unwrap_or("")),
            state: node
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("OPEN")
                .to_string(),
            head_ref: node
                .get("headRefName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            base_ref: node
                .get("baseRefName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            url: node
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            is_draft: node
                .get("isDraft")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ci_status: summarize_graphql_pr_ci(node),
            created_at: node
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            updated_at: node
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            review_decision: node
                .get("reviewDecision")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            first_review_at: earliest_review(&reviews),
            is_cross_repository: node
                .get("isCrossRepository")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            head_owner: node
                .get("headRepositoryOwner")
                .and_then(|o| o.get("login"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
    let has_more = page_info.as_ref().is_some_and(|p| p.has_next_page);
    let next_cursor = if has_more {
        page_info
            .and_then(|p| p.end_cursor)
            .filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(PaginatedSlice {
        items,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

fn parse_graphql_releases_connection(
    conn: &Value,
    base_html_url: &str,
) -> Result<PaginatedSlice<ReleaseInfo>, String> {
    let total_count = conn.get("totalCount").and_then(Value::as_u64);
    let page_info: Option<GqlPageInfo> = conn
        .get("pageInfo")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok());
    let nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("GraphQL releases connection missing nodes array")?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let tag_name = node
            .get("tagName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = node
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let url = node
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if !tag_name.trim().is_empty() {
                    format!(
                        "{}/releases/tag/{}",
                        base_html_url,
                        percent_encode_tag(tag_name.trim())
                    )
                } else {
                    format!("{}/releases", base_html_url)
                }
            });
        items.push(ReleaseInfo {
            tag_name,
            name,
            is_draft: node
                .get("isDraft")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_prerelease: node
                .get("isPrerelease")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_latest: node
                .get("isLatest")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            published_at: node
                .get("publishedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            created_at: node
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            url,
        });
    }
    let has_more = page_info.as_ref().is_some_and(|p| p.has_next_page);
    let next_cursor = if has_more {
        page_info
            .and_then(|p| p.end_cursor)
            .filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(PaginatedSlice {
        items,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

fn execute_graphql_section<T>(
    remote: &GitHubRepoRef,
    section: &str,
    field_expr: &str,
    full_selection: &str,
    compat_selection: Option<&str>,
    cursor: Option<&str>,
    parse: impl Fn(&Value) -> Result<PaginatedSlice<T>, String>,
) -> Result<PaginatedSlice<T>, CommandError> {
    let cursor = match cursor {
        Some(c) if !c.trim().is_empty() => Some(validate_pagination_cursor(c)?),
        _ => None,
    };
    let vars: Vec<(&str, &str)> = cursor.map(|c| vec![("after", c)]).unwrap_or_default();
    let query = build_single_section_graphql_query(field_expr, full_selection, cursor.is_some());
    let out = capture_gh_graphql_with_vars(remote, &query, &vars, Duration::from_secs(45))?;
    if !out.success {
        let msg = gh_api_error_message(&out);
        if let Some(compat) = compat_selection {
            if is_ghes_field_error(&msg) {
                let compat_query =
                    build_single_section_graphql_query(field_expr, compat, cursor.is_some());
                let retry = capture_gh_graphql_with_vars(
                    remote,
                    &compat_query,
                    &vars,
                    Duration::from_secs(45),
                )?;
                if retry.success {
                    let (conn, errors) = extract_graphql_connection(&retry.stdout, section)
                        .map_err(CommandError::from)?;
                    if let Some(conn) = conn {
                        let mut slice = parse(&conn).map_err(CommandError::from)?;
                        let warn = if errors.is_empty() {
                            format_graphql_cursor_warning(&msg)
                        } else {
                            format_graphql_cursor_warning(&errors.join("; "))
                        };
                        slice.warning = Some(warn);
                        return Ok(slice);
                    }
                }
            }
        }
        return Err(CommandError::from(format_graphql_cursor_warning(&msg)));
    }
    let (conn, errors) =
        extract_graphql_connection(&out.stdout, section).map_err(CommandError::from)?;
    if let Some(conn) = conn {
        let mut slice = parse(&conn).map_err(CommandError::from)?;
        if !errors.is_empty() {
            slice.warning = Some(format_graphql_cursor_warning(&errors.join("; ")));
        }
        Ok(slice)
    } else if !errors.is_empty() {
        let joined = errors.join("; ");
        if let Some(compat) = compat_selection {
            if is_ghes_field_error(&joined) {
                let compat_query =
                    build_single_section_graphql_query(field_expr, compat, cursor.is_some());
                let retry = capture_gh_graphql_with_vars(
                    remote,
                    &compat_query,
                    &vars,
                    Duration::from_secs(45),
                )?;
                if retry.success {
                    if let Ok((Some(conn), _)) = extract_graphql_connection(&retry.stdout, section)
                    {
                        let mut slice = parse(&conn).map_err(CommandError::from)?;
                        slice.warning = Some(format_graphql_cursor_warning(&joined));
                        return Ok(slice);
                    }
                }
            }
        }
        Err(CommandError::from(format_graphql_cursor_warning(&joined)))
    } else {
        Err(CommandError::from(format!(
            "GitHub GraphQL response omitted repository.{section}"
        )))
    }
}

fn list_issues_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<IssueInfo>, CommandError> {
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let field_expr = if cursor.is_some_and(|c| !c.trim().is_empty()) {
        format!(
            "issues(states: OPEN, first: {limit}, after: $after, orderBy: {{ field: CREATED_AT, direction: DESC }})"
        )
    } else {
        format!(
            "issues(states: OPEN, first: {limit}, orderBy: {{ field: CREATED_AT, direction: DESC }})"
        )
    };
    execute_graphql_section(
        remote,
        "issues",
        &field_expr,
        GQL_ISSUES_FIELDS,
        None,
        cursor,
        parse_graphql_issues_connection,
    )
}

#[cfg(test)]
fn parse_issue_list(stdout: &[u8], display_limit: usize) -> Result<(Vec<IssueInfo>, bool), String> {
    let mut issues: Vec<GhIssue> = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid issue data: {error}"))?;
    let truncated = issues.len() > display_limit;
    issues.truncate(display_limit);
    let issues = issues
        .into_iter()
        .map(|issue| IssueInfo {
            number: issue.number,
            title: sanitize_gh_title(&issue.title),
            state: issue.state,
            url: issue.url,
            labels: issue.labels.into_iter().map(|label| label.name).collect(),
            updated_at: issue.updated_at,
            author: issue.author.map(|author| author.login).unwrap_or_default(),
        })
        .collect();
    Ok((issues, truncated))
}

const OUTBOX_MARKER_PREFIX: &str = "<!-- gitpulse-outbox-idempotency: ";
const OUTBOX_MARKER_SUFFIX: &str = " -->";

/// HTML comment appended when creating an issue via the durable outbox so
/// crash recovery can relocate an already-created issue by idempotency key.
pub fn outbox_marker(idempotency_key: &str) -> String {
    format!(
        "{OUTBOX_MARKER_PREFIX}{}{OUTBOX_MARKER_SUFFIX}",
        idempotency_key.trim()
    )
}

/// Removes trailing outbox idempotency markers from an issue body so
/// `work_issue_sync` snapshots compare cleanly against the task's description.
pub fn strip_outbox_marker(body: &str) -> String {
    let mut current = body;
    loop {
        let trimmed_end = current.trim_end_matches(&[' ', '\t', '\r', '\n'][..]);
        let Some(start) = trimmed_end.rfind(OUTBOX_MARKER_PREFIX) else {
            break;
        };
        let Some(without_suffix) = trimmed_end.strip_suffix(OUTBOX_MARKER_SUFFIX) else {
            break;
        };
        // The prefix ends with a space and the suffix begins with one, so a body
        // that is the prefix followed by `-->` ends with the suffix while the
        // inner text would start after it ends. `get` refuses that range (and
        // any cut that is not a character boundary) where indexing panicked on
        // issue text GitPulse did not write.
        let Some(inner) = without_suffix.get(start + OUTBOX_MARKER_PREFIX.len()..) else {
            break;
        };
        if inner.contains("-->") || inner.contains('\n') || inner.contains('\r') {
            break;
        }
        current = trimmed_end[..start].trim_end_matches(&[' ', '\t', '\r', '\n'][..]);
    }
    current.to_string()
}

#[derive(Debug, Deserialize)]
struct GhIssueDetail {
    number: u64,
    title: String,
    #[serde(default)]
    body: String,
    state: String,
    url: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
}

fn issue_view_leading_args(number: &str) -> Vec<&str> {
    vec![
        "issue",
        "view",
        number,
        "--json",
        "number,title,body,state,url,labels,updatedAt",
    ]
}

fn issue_search_leading_args(search: &str) -> Vec<&str> {
    vec![
        "issue",
        "list",
        "--state",
        "all",
        "--search",
        search,
        "--limit",
        "5",
        "--json",
        "number,title,body,state,url,labels,updatedAt",
    ]
}

fn issue_detail_from_gh(issue: GhIssueDetail) -> Result<IssueDetail, String> {
    let state = match issue.state.trim().to_ascii_lowercase().as_str() {
        "open" => "open".to_string(),
        "closed" => "closed".to_string(),
        other => return Err(format!("GitHub returned unexpected issue state: {other}")),
    };
    Ok(IssueDetail {
        number: issue.number,
        title: sanitize_gh_title(&issue.title),
        body: sanitize_gh_body(&issue.body),
        state,
        url: issue.url,
        labels: issue
            .labels
            .into_iter()
            .map(|label| label.name.trim().to_string())
            .filter(|label| !label.is_empty())
            .collect(),
        updated_at: issue.updated_at,
    })
}

pub fn parse_issue_view(stdout: &[u8]) -> Result<IssueDetail, String> {
    let issue: GhIssueDetail = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid issue detail: {error}"))?;
    issue_detail_from_gh(issue)
}

pub fn parse_issue_search(stdout: &[u8]) -> Result<Vec<IssueDetail>, String> {
    let issues: Vec<GhIssueDetail> = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid issue search data: {error}"))?;
    issues.into_iter().map(issue_detail_from_gh).collect()
}

pub fn view_issue(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<IssueDetail, CommandError> {
    if number == 0 {
        return Err("Invalid issue number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let number = number.to_string();
    let stdout = run_gh(
        remote,
        &issue_view_leading_args(&number),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    parse_issue_view(&stdout).map_err(CommandError::from)
}

pub fn find_issue_by_marker(
    repo_path: &str,
    remote: &GitHubRepoRef,
    idempotency_key: &str,
) -> Result<Option<IssueDetail>, CommandError> {
    validate_outbox_idempotency_key(idempotency_key).map_err(CommandError::from)?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let marker = outbox_marker(idempotency_key);
    let query = format!("\"{marker}\" in:body");
    let stdout = run_gh(
        remote,
        &issue_search_leading_args(&query),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    let candidates = parse_issue_search(&stdout).map_err(CommandError::from)?;
    Ok(candidates
        .into_iter()
        .find(|issue| issue.body.contains(&marker)))
}

fn validate_outbox_idempotency_key(key: &str) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("Outbox idempotency key must be 1 to 128 characters".into());
    }
    if trimmed.contains("-->")
        || trimmed.contains('"')
        || trimmed
            .chars()
            .any(|c| c.is_control() || BIDI_OVERRIDE_CHARS.contains(&c))
    {
        return Err("Outbox idempotency key contains unsupported characters".into());
    }
    Ok(())
}

/// Display cap for the open-PR list.
const PR_DISPLAY_LIMIT: usize = 50;

fn list_pull_requests_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<PullRequestInfo>, CommandError> {
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let field_expr = if cursor.is_some_and(|c| !c.trim().is_empty()) {
        format!(
            "pullRequests(states: OPEN, first: {limit}, after: $after, orderBy: {{ field: CREATED_AT, direction: DESC }})"
        )
    } else {
        format!(
            "pullRequests(states: OPEN, first: {limit}, orderBy: {{ field: CREATED_AT, direction: DESC }})"
        )
    };
    execute_graphql_section(
        remote,
        "pullRequests",
        &field_expr,
        GQL_PRS_FIELDS_FULL,
        Some(GQL_PRS_FIELDS_COMPAT),
        cursor,
        parse_graphql_prs_connection,
    )
}

#[cfg(test)]
#[derive(Debug, Deserialize)]
struct GhWorkflowRun {
    #[serde(rename = "databaseId")]
    database_id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    #[serde(rename = "headBranch")]
    head_branch: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    #[serde(rename = "displayTitle")]
    display_title: Option<String>,
    #[serde(rename = "startedAt")]
    started_at: Option<String>,
    #[serde(rename = "updatedAt")]
    updated_at: Option<String>,
    #[serde(rename = "headSha")]
    head_sha: Option<String>,
    #[serde(default)]
    event: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRunsResp {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    workflow_runs: Vec<RestWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRun {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_branch: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    run_started_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    event: Option<String>,
}

/// Display cap for the recent workflow-run list.
const RUN_DISPLAY_LIMIT: usize = 20;

fn parse_page_cursor(cursor: Option<&str>) -> Result<usize, CommandError> {
    match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(1),
        Some(raw) => {
            let valid = validate_pagination_cursor(raw)?;
            let page = valid
                .parse::<usize>()
                .map_err(|_| CommandError::from("Invalid numeric page cursor"))?;
            if page == 0 {
                return Err(CommandError::from("Page cursor must be >= 1"));
            }
            Ok(page)
        }
    }
}

fn parse_workflow_runs_rest(
    stdout: &[u8],
    page: usize,
    page_size: usize,
) -> Result<PaginatedSlice<WorkflowRunInfo>, String> {
    let resp: RestWorkflowRunsResp = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh workflow-run REST output: {e}"))?;
    let total_count = resp.total_count;
    let items: Vec<WorkflowRunInfo> = resp
        .workflow_runs
        .into_iter()
        .map(|run| {
            let conclusion = run.conclusion.unwrap_or_default();
            WorkflowRunInfo {
                id: run.id,
                name: run.name,
                title: run.display_title.unwrap_or_default(),
                outcome: outcome::classify(&run.status, &conclusion),
                status: run.status,
                conclusion,
                head_branch: run.head_branch.unwrap_or_default(),
                url: run.html_url,
                created_at: run.created_at.unwrap_or_default(),
                started_at: run.run_started_at.unwrap_or_default(),
                updated_at: run.updated_at.unwrap_or_default(),
                head_sha: run.head_sha.unwrap_or_default(),
                event: run.event.unwrap_or_default(),
            }
        })
        .collect();
    let page_end = page.saturating_mul(page_size) as u64;
    let has_more = match total_count {
        Some(total) => !items.is_empty() && page_end < total,
        None => items.len() >= page_size,
    };
    let next_cursor = has_more.then(|| (page + 1).to_string());
    Ok(PaginatedSlice {
        items,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

fn list_workflow_runs_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<WorkflowRunInfo>, CommandError> {
    let page = parse_page_cursor(cursor)?;
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let endpoint = format!(
        "repos/{}/{}/actions/runs?per_page={limit}&page={page}",
        remote.owner, remote.name
    );
    let out = capture_gh_api(remote, &endpoint, Duration::from_secs(45))?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_workflow_runs_rest(&out.stdout, page, limit).map_err(CommandError::from)
}

#[cfg(test)]
fn parse_pr_list(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<PullRequestInfo>, bool), String> {
    let mut prs: Vec<GhPullRequest> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request output: {e}"))?;
    let truncated = prs.len() > display_limit;
    prs.truncate(display_limit);
    let prs = prs
        .into_iter()
        .map(|pr| PullRequestInfo {
            number: pr.number,
            title: sanitize_gh_title(&pr.title),
            state: pr.state,
            head_ref: pr.head_ref_name,
            base_ref: pr.base_ref_name,
            url: pr.url,
            is_draft: pr.is_draft,
            ci_status: summarize_checks(&pr.status_check_rollup),
            first_review_at: earliest_review(&pr.reviews),
            created_at: pr.created_at.unwrap_or_default(),
            updated_at: pr.updated_at.unwrap_or_default(),
            review_decision: pr.review_decision.unwrap_or_default(),
            is_cross_repository: pr.is_cross_repository,
            head_owner: pr
                .head_repository_owner
                .map(|o| o.login)
                .unwrap_or_default(),
        })
        .collect();
    Ok((prs, truncated))
}

#[cfg(test)]
fn parse_workflow_runs(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<WorkflowRunInfo>, bool), String> {
    let mut runs: Vec<GhWorkflowRun> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh workflow-run output: {e}"))?;
    let truncated = runs.len() > display_limit;
    runs.truncate(display_limit);
    let runs = runs
        .into_iter()
        .map(|run| {
            let conclusion = run.conclusion.unwrap_or_default();
            WorkflowRunInfo {
                id: run.database_id,
                name: run.name,
                title: run.display_title.unwrap_or_default(),
                outcome: outcome::classify(&run.status, &conclusion),
                status: run.status,
                conclusion,
                head_branch: run.head_branch.unwrap_or_default(),
                url: run.url,
                created_at: run.created_at.unwrap_or_default(),
                started_at: run.started_at.unwrap_or_default(),
                updated_at: run.updated_at.unwrap_or_default(),
                head_sha: run.head_sha.unwrap_or_default(),
                event: run.event.unwrap_or_default(),
            }
        })
        .collect();
    Ok((runs, truncated))
}

#[cfg(test)]
#[derive(Debug, Deserialize)]
struct GhRelease {
    #[serde(rename = "tagName", default)]
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "isPrerelease", default)]
    is_prerelease: bool,
    #[serde(rename = "isLatest", default)]
    is_latest: bool,
    #[serde(rename = "publishedAt", default)]
    published_at: Option<String>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

const RELEASE_DISPLAY_LIMIT: usize = 50;

#[cfg(test)]
fn release_list_leading_args(fetch_limit: &str) -> Vec<String> {
    [
        "release",
        "list",
        "--limit",
        fetch_limit,
        "--json",
        "tagName,name,isDraft,isLatest,isPrerelease,publishedAt,createdAt",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect()
}

fn list_releases_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<ReleaseInfo>, CommandError> {
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let field_expr = if cursor.is_some_and(|c| !c.trim().is_empty()) {
        format!(
            "releases(first: {limit}, after: $after, orderBy: {{ field: CREATED_AT, direction: DESC }})"
        )
    } else {
        format!("releases(first: {limit}, orderBy: {{ field: CREATED_AT, direction: DESC }})")
    };
    let base_url = remote.html_url();
    execute_graphql_section(
        remote,
        "releases",
        &field_expr,
        GQL_RELEASES_FIELDS_FULL,
        Some(GQL_RELEASES_FIELDS_COMPAT),
        cursor,
        |conn| parse_graphql_releases_connection(conn, &base_url),
    )
}

/// Percent-encodes every byte outside a URL-safe tag vocabulary so a
/// repo-controlled tag name (`v1..<script>`, spaces, `#`) can only ever
/// produce a well-formed link, never a mangled or misparsed one. `/` is
/// kept verbatim: slash-bearing tags are real and encode to themselves.
///
/// Canonical for the crate: [`crate::updates`] builds the same
/// `/releases/tag/<tag>` link and calls this rather than keeping a second
/// encoder that could be hardened on one side only.
pub(crate) fn percent_encode_tag(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    for byte in tag.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
fn parse_release_list(
    stdout: &[u8],
    base_html_url: &str,
    display_limit: usize,
) -> Result<(Vec<ReleaseInfo>, bool), String> {
    let mut releases: Vec<GhRelease> = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid release data: {error}"))?;
    let truncated = releases.len() > display_limit;
    releases.truncate(display_limit);
    let releases = releases
        .into_iter()
        .map(|rel| {
            let url = if let Some(u) = rel.url.filter(|s| !s.trim().is_empty()) {
                u
            } else if !rel.tag_name.trim().is_empty() {
                format!(
                    "{}/releases/tag/{}",
                    base_html_url,
                    percent_encode_tag(rel.tag_name.trim())
                )
            } else {
                format!("{}/releases", base_html_url)
            };
            ReleaseInfo {
                tag_name: rel.tag_name,
                name: rel.name,
                is_draft: rel.is_draft,
                is_prerelease: rel.is_prerelease,
                is_latest: rel.is_latest,
                published_at: rel.published_at.unwrap_or_default(),
                created_at: rel.created_at.unwrap_or_default(),
                url,
            }
        })
        .collect();
    Ok((releases, truncated))
}

/// Upper bound on open Dependabot alerts shown in the Health view. One extra
/// row is fetched so a capped result is reported instead of silently looking
/// complete.
const ALERT_DISPLAY_LIMIT: usize = 50;

/// Loads open Dependabot alerts for the opened repository via `gh api`.
///
/// Never fails the caller: every condition that prevents the fetch (no GitHub
/// remote, no `gh` CLI, API error) comes back as a [`DependabotReport`] with
/// `available: false` and an explicit reason, so the UI can distinguish "no
/// open alerts" from "could not check".
pub fn load_dependabot_alerts(repo_path: &str) -> DependabotReport {
    load_alert_outcome(repo_path, list_dependabot_alerts).into()
}

/// What fetching one alert family produced, before it takes the wire shape of
/// [`DependabotReport`] or [`CodeScanningReport`] (the two share every field
/// but the alert row type, and the IPC type contract pins each by name).
struct AlertOutcome<T> {
    available: bool,
    cli_present: bool,
    is_github_remote: bool,
    slug: String,
    alerts: Vec<T>,
    truncated: bool,
    total_count: Option<u64>,
    has_more: bool,
    next_cursor: Option<String>,
    partial_tiers: Vec<String>,
    error: Option<String>,
    unavailable_reason: Option<GithubUnavailableReason>,
}

impl<T> AlertOutcome<T> {
    /// A fetch that never ran to an answer (the worker died or was
    /// cancelled): unavailable with `error`, never an empty success.
    fn transport_failure(error: String) -> Self {
        Self {
            available: false,
            cli_present: false,
            is_github_remote: false,
            slug: String::new(),
            alerts: Vec::new(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            partial_tiers: Vec::new(),
            error: Some(error),
            unavailable_reason: Some(GithubUnavailableReason::Transport),
        }
    }
}

macro_rules! report_from_outcome {
    ($report:ident, $alert:ty) => {
        impl From<AlertOutcome<$alert>> for $report {
            fn from(o: AlertOutcome<$alert>) -> Self {
                Self {
                    available: o.available,
                    cli_present: o.cli_present,
                    is_github_remote: o.is_github_remote,
                    slug: o.slug,
                    alerts: o.alerts,
                    truncated: o.truncated,
                    total_count: o.total_count,
                    has_more: o.has_more,
                    next_cursor: o.next_cursor,
                    partial_tiers: o.partial_tiers,
                    error: o.error,
                    unavailable_reason: o.unavailable_reason,
                }
            }
        }

        impl $report {
            /// The report for a fetch that never ran to an answer.
            pub fn transport_failure(error: String) -> Self {
                AlertOutcome::transport_failure(error).into()
            }
        }
    };
}
report_from_outcome!(DependabotReport, DependabotAlertInfo);
report_from_outcome!(CodeScanningReport, CodeScanningAlertInfo);

/// Probes `gh`, finds the GitHub remote, and fetches one alert family.
///
/// The single owner of the fail-closed contract both alert loaders share:
/// every condition that prevents the fetch (no GitHub remote, no `gh` CLI, API
/// error) comes back as an [`AlertOutcome`] with `available: false` and an
/// explicit reason, never as an empty success.
fn load_alert_outcome<T>(
    repo_path: &str,
    list: impl FnOnce(&GitHubRepoRef) -> Result<AlertList<T>, CommandError>,
) -> AlertOutcome<T> {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        // Not an error: a local-only repository simply has no alert data.
        Ok(None) => return unavailable_alert_outcome(cli_present, false, String::new(), None),
        Err(e) => {
            return unavailable_alert_outcome(
                cli_present,
                false,
                String::new(),
                Some(e.into_message()),
            )
        }
    };
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return unavailable_alert_outcome(cli_present, true, remote.slug(), Some(reason));
    }
    match list(&remote) {
        Ok(listed) => AlertOutcome {
            available: true,
            cli_present: true,
            is_github_remote: true,
            slug: remote.slug(),
            alerts: listed.alerts,
            truncated: listed.truncated,
            total_count: listed.total_count,
            has_more: listed.has_more,
            next_cursor: listed.next_cursor,
            partial_tiers: listed.partial_tiers,
            error: None,
            unavailable_reason: None,
        },
        Err(e) => unavailable_alert_outcome(true, true, remote.slug(), Some(e.into_message())),
    }
}

fn unavailable_alert_outcome<T>(
    cli_present: bool,
    is_github_remote: bool,
    slug: String,
    error: Option<String>,
) -> AlertOutcome<T> {
    let unavailable_reason = Some(classify_github_unavailable(
        is_github_remote,
        cli_present,
        error.as_deref(),
    ));
    AlertOutcome {
        available: false,
        cli_present,
        is_github_remote,
        slug,
        alerts: Vec::new(),
        truncated: false,
        total_count: None,
        has_more: false,
        next_cursor: None,
        partial_tiers: Vec::new(),
        error,
        unavailable_reason,
    }
}

/// What listing one alert family produced: the capped rows, whether more
/// exist, pagination metadata, and which severity tiers could not be read.
struct AlertList<T> {
    alerts: Vec<T>,
    truncated: bool,
    total_count: Option<u64>,
    has_more: bool,
    next_cursor: Option<String>,
    partial_tiers: Vec<String>,
}

impl<T> AlertList<T> {
    /// A list missing a tier is a lower bound whatever the cap said, so the
    /// consumer's "at least N" wording follows from `truncated`.
    fn new(
        alerts: Vec<T>,
        truncated: bool,
        total_count: Option<u64>,
        has_more: bool,
        next_cursor: Option<String>,
        partial_tiers: Vec<String>,
    ) -> Self {
        let is_truncated = truncated || has_more || !partial_tiers.is_empty();
        Self {
            truncated: is_truncated,
            alerts,
            total_count,
            has_more,
            next_cursor,
            partial_tiers,
        }
    }
}

fn fetch_dependabot_total_count(remote: &GitHubRepoRef) -> Option<u64> {
    let query = "query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { vulnerabilityAlerts(states: OPEN) { totalCount } } }";
    let out = capture_gh_graphql(remote, query, Duration::from_secs(15)).ok()?;
    if !out.success {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    val.get("data")?
        .get("repository")?
        .get("vulnerabilityAlerts")?
        .get("totalCount")?
        .as_u64()
}

fn list_dependabot_alerts(
    remote: &GitHubRepoRef,
) -> Result<AlertList<DependabotAlertInfo>, CommandError> {
    let endpoint = format!(
        "repos/{}/{}/dependabot/alerts?state=open",
        remote.owner, remote.name
    );
    let (fetched, next_cursor) = fetch_alerts_worst_first_with_cursor(
        remote,
        &endpoint,
        &["critical", "high", "medium", "low"],
    )?;
    let (alerts, body_truncated) = parse_dependabot_alerts(&fetched.text, ALERT_DISPLAY_LIMIT)?;
    let has_more = next_cursor.is_some() || body_truncated;
    let total_count = if has_more || !fetched.partial_tiers.is_empty() {
        fetch_dependabot_total_count(remote)
    } else {
        Some(alerts.len() as u64)
    };
    Ok(AlertList::new(
        alerts,
        body_truncated,
        total_count,
        has_more,
        next_cursor,
        fetched.partial_tiers,
    ))
}

fn list_dependabot_alerts_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<DependabotAlertInfo>, CommandError> {
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let mut endpoint = format!(
        "repos/{}/{}/dependabot/alerts?state=open&per_page={limit}",
        remote.owner, remote.name
    );
    if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        let valid = validate_pagination_cursor(c)?;
        endpoint.push_str("&after=");
        endpoint.push_str(&percent_encode_query_value(valid));
    }
    let out = capture_gh_api_with_headers(remote, &endpoint, ALERT_FETCH_DEADLINE)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    let raw = out.stdout_text();
    let (headers, body) = split_http_headers_and_body(&raw);
    let next_cursor = headers
        .get("link")
        .and_then(|link| parse_link_next_cursor(link));
    let (alerts, _) = parse_dependabot_alerts(body, limit)?;
    let has_more = next_cursor.is_some();
    let total_count = if cursor.is_none() && !has_more {
        Some(alerts.len() as u64)
    } else if cursor.is_none() {
        fetch_dependabot_total_count(remote)
    } else {
        None
    };
    Ok(PaginatedSlice {
        items: alerts,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

/// Largest page the alerts REST endpoints serve.
const ALERT_PAGE_MAX: usize = 100;

/// Severity tiers asked for at once. Three keeps the wait to a couple of
/// rounds without turning one Health open into a burst of `gh` processes.
const ALERT_TIER_CONCURRENCY: usize = 3;

/// One deadline over a whole alert fetch (the first page and every tier). A
/// request that has not answered by then is reported as missing, not waited on:
/// a single `gh api` call was allowed 45 s and a fetch could stack several.
const ALERT_FETCH_DEADLINE: Duration = Duration::from_secs(20);

/// The open alerts of one family as a JSON array, and the severity tiers that
/// array is missing.
struct AlertFetch {
    text: String,
    /// Tiers whose request failed or was cut off by [`ALERT_FETCH_DEADLINE`].
    partial_tiers: Vec<String>,
}

/// One page of alerts: the `query` suffix (`""` or `&severity=high`), the page
/// size, and the longest the request may take.
type AlertPageFetch<'a> =
    dyn Fn(&str, usize, Duration) -> Result<Vec<Value>, CommandError> + Sync + 'a;

/// The worst open alerts of one family: every alert when they fit one page,
/// else the worst [`ALERT_DISPLAY_LIMIT`] + 1.
///
/// "Sort worst-first, then cap" only ranks what was fetched, and the first 51
/// rows are the newest 51 — a critical alert beyond them was never seen. So:
/// one full-size page first, which is the whole answer for nearly every
/// repository; only when that page is full (more may exist) are the severities
/// asked for, worst first, [`ALERT_TIER_CONCURRENCY`] at a time, until the cap
/// is passed. Whatever the cap then drops is no worse than what is kept.
///
/// A tier that fails or misses the deadline does not discard the others: it is
/// named in [`AlertFetch::partial_tiers`] and the newest-first page stands in
/// for what it would have contributed. Only the first page failing fails the
/// fetch, since then nothing is known.
fn fetch_alerts_worst_first_with_cursor(
    remote: &GitHubRepoRef,
    endpoint: &str,
    tiers: &[&str],
) -> Result<(AlertFetch, Option<String>), CommandError> {
    let first_next_cursor = std::sync::Mutex::new(None::<String>);
    let page =
        |query: &str, per_page: usize, timeout: Duration| -> Result<Vec<Value>, CommandError> {
            let url = format!("{endpoint}&per_page={per_page}{query}");
            let out = if query.is_empty() {
                capture_gh_api_with_headers(remote, &url, timeout)?
            } else {
                capture_gh_api(remote, &url, timeout)?
            };
            if !out.success {
                return Err(gh_api_error_message(&out).into());
            }
            let raw = out.stdout_text();
            let body = if query.is_empty() {
                let (headers, body) = split_http_headers_and_body(&raw);
                if let Some(cursor) = headers
                    .get("link")
                    .and_then(|link| parse_link_next_cursor(link))
                {
                    if let Ok(mut guard) = first_next_cursor.lock() {
                        *guard = Some(cursor);
                    }
                }
                body
            } else {
                raw.as_str()
            };
            match serde_json::from_str::<Value>(body.trim()) {
                Ok(Value::Array(rows)) => Ok(rows),
                Ok(_) => Err("alerts payload must be an array".into()),
                Err(error) => Err(format!("could not parse gh alerts output: {error}").into()),
            }
        };
    let fetched = collect_alerts_worst_first(&page, tiers, Instant::now() + ALERT_FETCH_DEADLINE)?;
    let cursor = first_next_cursor.into_inner().ok().flatten();
    Ok((fetched, cursor))
}

/// [`fetch_alerts_worst_first`] over an injected page fetcher and deadline.
fn collect_alerts_worst_first(
    page: &AlertPageFetch<'_>,
    tiers: &[&str],
    deadline: Instant,
) -> Result<AlertFetch, CommandError> {
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let json = |rows: &[Value]| serde_json::to_string(rows).map_err(|e| e.to_string());
    let first = page("", ALERT_PAGE_MAX, remaining())?;
    if first.len() < ALERT_PAGE_MAX {
        return Ok(AlertFetch {
            text: json(&first)?,
            partial_tiers: Vec::new(),
        });
    }
    // An alert can answer to two tiers (its CodeQL and its security severity);
    // count it once.
    let mut seen = std::collections::HashSet::new();
    let mut worst: Vec<Value> = Vec::new();
    let mut partial_tiers: Vec<String> = Vec::new();
    let mut next = 0;
    while next < tiers.len() && worst.len() <= ALERT_DISPLAY_LIMIT {
        let budget = remaining();
        if budget.is_zero() {
            partial_tiers.extend(tiers[next..].iter().map(|tier| (*tier).to_string()));
            break;
        }
        let wave = &tiers[next..tiers.len().min(next + ALERT_TIER_CONCURRENCY)];
        next += wave.len();
        let answers: Vec<Result<Vec<Value>, CommandError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = wave
                .iter()
                .map(|tier| {
                    let query = format!("&severity={tier}");
                    scope.spawn(move || page(&query, ALERT_DISPLAY_LIMIT + 1, budget))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("alert tier worker panicked".into()))
                })
                .collect()
        });
        for (tier, answer) in wave.iter().zip(answers) {
            match answer {
                Ok(rows) => {
                    for row in rows {
                        if seen.insert(row.get("number").and_then(Value::as_u64)) {
                            worst.push(row);
                        }
                    }
                }
                Err(error) => {
                    log::warn!(target: "github", "alert tier {tier} not fetched: {error}", error = error.message());
                    partial_tiers.push((*tier).to_string());
                }
            }
        }
    }
    if !partial_tiers.is_empty() {
        // What the missing tiers would have added is unknown; the newest page
        // is the one view of them that was actually read.
        for row in first {
            if seen.insert(row.get("number").and_then(Value::as_u64)) {
                worst.push(row);
            }
        }
    }
    Ok(AlertFetch {
        text: json(&worst)?,
        partial_tiers,
    })
}

/// Extra flags that pin a read-only `gh api` call to this remote's host.
///
/// Deliberately not [`gh_repo_flags`]: `gh api` rejects `--repo`
/// ("unknown flag"), which used to fail every Dependabot fetch. No repo flag
/// is needed because the REST endpoint path already names the repository;
/// hostname pinning still matters for GitHub Enterprise remotes.
pub(crate) fn api_host_flags(remote: &GitHubRepoRef) -> Vec<String> {
    if remote.host.eq_ignore_ascii_case("github.com") {
        Vec::new()
    } else {
        vec!["--hostname".to_string(), remote.host.clone()]
    }
}

/// Runs one read-only `gh api` call pinned to this remote's host.
pub(crate) fn capture_gh_api(
    remote: &GitHubRepoRef,
    endpoint: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    capture_gh_api_with_request_headers(remote, endpoint, &[], timeout)
}

/// Runs one read-only `gh api` call with optional `-H` request headers, pinned to this remote's host.
fn capture_gh_api_with_request_headers(
    remote: &GitHubRepoRef,
    endpoint: &str,
    headers: &[&str],
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    let mut args: Vec<String> = vec!["api".to_string(), endpoint.to_string()];
    for header in headers {
        args.push("-H".to_string());
        args.push((*header).to_string());
    }
    args.extend(api_host_flags(remote));
    capture_gh_args(&args, timeout)
}

/// Runs one read-only `gh api -i` call to include HTTP response headers (e.g. `Link`).
fn capture_gh_api_with_headers(
    remote: &GitHubRepoRef,
    endpoint: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    let mut args: Vec<String> = vec!["api".to_string(), "-i".to_string(), endpoint.to_string()];
    args.extend(api_host_flags(remote));
    capture_gh_args(&args, timeout)
}

/// Splits `gh api -i` output into lowercased HTTP response headers and body.
fn split_http_headers_and_body(raw: &str) -> (std::collections::HashMap<String, String>, &str) {
    let mut headers = std::collections::HashMap::new();
    let trimmed = raw.trim_start();
    if !trimmed.starts_with("HTTP/") {
        return (headers, raw);
    }
    let sep = trimmed
        .find("\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| trimmed.find("\n\n").map(|i| (i, 2)));
    let Some((idx, len)) = sep else {
        return (headers, raw);
    };
    let head = &trimmed[..idx];
    let body = &trimmed[idx + len..];
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    (headers, body)
}

/// Parses an RFC 5988 `Link` header and extracts the `after` or `page` query
/// parameter from the `rel="next"` entry.
pub(crate) fn parse_link_next_cursor(link_header: &str) -> Option<String> {
    for part in link_header.split(',') {
        let mut segments = part.split(';');
        let url_part = segments.next()?.trim();
        let is_next = segments.any(|seg| {
            let trimmed = seg.trim();
            trimmed.eq_ignore_ascii_case("rel=\"next\"") || trimmed.eq_ignore_ascii_case("rel=next")
        });
        if !is_next {
            continue;
        }
        let raw_url = url_part.strip_prefix('<')?.strip_suffix('>')?.trim();
        let parsed = url::Url::parse(raw_url).ok()?;
        let mut page_fallback: Option<String> = None;
        for (k, v) in parsed.query_pairs() {
            if k == "after" && !v.trim().is_empty() {
                return Some(v.into_owned());
            }
            if k == "page" && !v.trim().is_empty() {
                page_fallback = Some(v.into_owned());
            }
        }
        if page_fallback.is_some() {
            return page_fallback;
        }
    }
    None
}

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Argv of a read-only `gh api graphql` call for this remote with optional
/// extra raw string variables. Every variable goes in as `-f` (raw strings),
/// never `-F`, which reads `@file` and guesses types.
pub(crate) fn gh_graphql_args_with_vars(
    remote: &GitHubRepoRef,
    query: &str,
    extra_vars: &[(&str, &str)],
) -> Vec<String> {
    let mut args: Vec<String> = vec!["api".to_string(), "graphql".to_string()];
    for (key, value) in [
        ("owner", remote.owner.as_str()),
        ("name", remote.name.as_str()),
        ("query", query),
    ] {
        args.push("-f".to_string());
        args.push(format!("{key}={value}"));
    }
    for &(key, value) in extra_vars {
        args.push("-f".to_string());
        args.push(format!("{key}={value}"));
    }
    args.extend(api_host_flags(remote));
    args
}

/// Argv of a read-only `gh api graphql` call for this remote. Variables go in
/// as `-f` (raw strings), never `-F`, which reads `@file` and guesses types.
pub(crate) fn gh_graphql_args(remote: &GitHubRepoRef, query: &str) -> Vec<String> {
    gh_graphql_args_with_vars(remote, query, &[])
}

/// Runs one read-only `gh api graphql` call pinned to this remote's host.
fn capture_gh_graphql(
    remote: &GitHubRepoRef,
    query: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    capture_gh_args(&gh_graphql_args(remote, query), timeout)
}

/// Runs one read-only `gh api graphql` call with extra `-f` string variables.
fn capture_gh_graphql_with_vars(
    remote: &GitHubRepoRef,
    query: &str,
    extra_vars: &[(&str, &str)],
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    capture_gh_args(
        &gh_graphql_args_with_vars(remote, query, extra_vars),
        timeout,
    )
}

fn capture_gh_args(args: &[String], timeout: Duration) -> Result<CapturedOutput, CommandError> {
    crate::offline::ensure_online("run GitHub CLI network request")?;
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    capture_command("gh", &refs, None, timeout, &[])
}

/// One repository returned by `gh repo list` for the clone picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepoItem {
    pub name_with_owner: String,
    pub description: String,
    pub url: String,
    pub ssh_url: String,
    pub is_private: bool,
    pub updated_at: String,
}

/// Result of listing the authenticated user's GitHub repositories via `gh`.
///
/// Carries its own `cli_present` and `error` state rather than rejecting IPC so
/// the clone modal can distinguish a missing CLI, an unauthenticated CLI, and
/// an account with no repositories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepoListReport {
    pub cli_present: bool,
    pub repos: Vec<GitHubRepoItem>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRepoEntry {
    #[serde(rename = "nameWithOwner", default)]
    name_with_owner: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(rename = "sshUrl", default)]
    ssh_url: String,
    #[serde(rename = "isPrivate", default)]
    is_private: bool,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
}

/// Parses the JSON output of `gh repo list --limit 100 --json ...`.
pub fn parse_github_repo_list(stdout: &[u8]) -> Result<Vec<GitHubRepoItem>, String> {
    let entries: Vec<GhRepoEntry> = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid repository data: {error}"))?;
    Ok(entries
        .into_iter()
        .map(|entry| GitHubRepoItem {
            name_with_owner: entry.name_with_owner,
            description: entry.description.unwrap_or_default(),
            url: entry.url,
            ssh_url: entry.ssh_url,
            is_private: entry.is_private,
            updated_at: entry.updated_at,
        })
        .collect())
}

fn github_repo_list_args() -> Vec<String> {
    [
        "repo",
        "list",
        "--limit",
        "100",
        "--json",
        "nameWithOwner,description,url,sshUrl,isPrivate,updatedAt",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect()
}

fn list_github_repos_with<F>(probe: &ToolProbe, run: F) -> GitHubRepoListReport
where
    F: FnOnce(&[String], Duration) -> Result<CapturedOutput, CommandError>,
{
    if let Some(reason) = gh_unavailable_reason(probe) {
        return GitHubRepoListReport {
            cli_present: gh_cli_reported_present(probe),
            repos: Vec::new(),
            error: Some(reason),
        };
    }

    let args = github_repo_list_args();
    let captured = match run(&args, Duration::from_secs(30)) {
        Ok(output) => output,
        Err(err) => {
            return GitHubRepoListReport {
                cli_present: true,
                repos: Vec::new(),
                error: Some(bounded_error(err.into_message())),
            };
        }
    };

    if !captured.success {
        let stderr = String::from_utf8_lossy(&captured.stderr).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else {
            let stdout = String::from_utf8_lossy(&captured.stdout).trim().to_string();
            if !stdout.is_empty() {
                stdout
            } else {
                format!("gh repo list exited with status {}", captured.status_code)
            }
        };
        return GitHubRepoListReport {
            cli_present: true,
            repos: Vec::new(),
            error: Some(bounded_error(detail)),
        };
    }

    match parse_github_repo_list(&captured.stdout) {
        Ok(repos) => GitHubRepoListReport {
            cli_present: true,
            repos,
            error: None,
        },
        Err(err) => GitHubRepoListReport {
            cli_present: true,
            repos: Vec::new(),
            error: Some(err),
        },
    }
}

/// Lists up to 100 repositories accessible to the authenticated `gh` user.
pub fn list_github_repos() -> GitHubRepoListReport {
    let probe = probe_gh_cli();
    list_github_repos_with(&probe, capture_gh_args)
}

/// HTTP status printed by `gh` (`gh: HTTP 404`), never the process exit code.
///
/// `CapturedOutput.status_code` is `gh`'s exit status. A missing CodeQL setup
/// is HTTP 404 with exit 1; splicing the exit onto the JSON `message` reported
/// `(HTTP 1)` for a successful explanation of repository settings.
pub(crate) fn http_status_from_gh_text(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"HTTP") {
            let mut j = i + 4;
            if j < bytes.len() && bytes[j] == b'/' {
                j += 1;
                while j < bytes.len() && bytes[j] != b' ' && bytes[j] != b'\t' {
                    j += 1;
                }
            }
            let mut skipped = false;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
                skipped = true;
            }
            // `HTTP` must be a token (`HTTP 404` / `HTTP/1.1 404`), not a
            // prefix of `HTTPS` or `http://`.
            if skipped {
                if let Some(code) = parse_http_status_digits(&bytes[j..]) {
                    return Some(code);
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_http_status_digits(digits: &[u8]) -> Option<u16> {
    if digits.len() >= 3
        && digits[0].is_ascii_digit()
        && digits[1].is_ascii_digit()
        && digits[2].is_ascii_digit()
        && !digits.get(3).is_some_and(u8::is_ascii_digit)
    {
        let code = u16::from(digits[0] - b'0') * 100
            + u16::from(digits[1] - b'0') * 10
            + u16::from(digits[2] - b'0');
        (100..=599).contains(&code).then_some(code)
    } else {
        None
    }
}

/// GitHub error objects carry `"status": "404"` (string or number). Arrays of
/// alerts must not yield a status — that field is a check run state there.
fn json_http_status(value: &Value) -> Option<u16> {
    if !value.is_object() {
        return None;
    }
    let status = value.get("status")?;
    let code = match status {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    u16::try_from(code).ok().filter(|c| (100..=599).contains(c))
}

fn http_status_from_gh_output(output: &CapturedOutput) -> Option<u16> {
    http_status_from_gh_text(&output.stderr_text())
        .or_else(|| http_status_from_gh_text(&output.stdout_text()))
}

/// True when GitHub's own message says the security product is off or has
/// never produced a result — not a missing scope, not a transport failure.
///
/// `"no analysis found"` is GitHub's 404 for `GET .../code-scanning/alerts`
/// on a repository that has never run CodeQL. That is the empty product,
/// not a GitPulse check failure. A process exit of 1 spliced as
/// `(HTTP 1)` must not change the classification: status parsing refuses
/// non-3-digit codes, so this phrase is what remains.
fn is_product_disabled_message(message: &str) -> bool {
    let text = message.trim().to_ascii_lowercase();
    if text.is_empty() {
        return false;
    }
    text.contains("code scanning is not enabled")
        || text.contains("code scanning is disabled")
        || text.contains("advanced security must be enabled")
        || text.contains("dependabot alerts are disabled")
        || text.contains("dependabot alerts are not enabled")
        || text.contains("dependabot is not enabled")
        || text.contains("dependabot is not currently enabled")
        || text.contains("no analysis found")
}

/// True when GitHub's own prose says a 403 is a rate limit (primary
/// "API rate limit exceeded" or the secondary / abuse limits), not a missing
/// scope: GitHub answers both with 403, and only 429 is unambiguous.
fn is_rate_limit_message(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    text.contains("rate limit exceeded")
        || text.contains("secondary rate limit")
        || text.contains("abuse detection")
}

/// Seconds to wait before retrying, when the failure text carries one:
/// `Retry-After: N`, `X-RateLimit-Reset: <epoch seconds>` (against `now_epoch`)
/// or "try again in N seconds/minutes". `None` when GitHub gave no figure.
fn rate_limit_wait_secs(text: &str, now_epoch: u64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let number_after = |key: &str| -> Option<u64> {
        let rest = &lower[lower.find(key)? + key.len()..];
        let digits: String = rest
            .trim_start_matches([':', ' ', '='])
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    };
    if let Some(n) = number_after("retry-after") {
        return Some(n);
    }
    if let Some(reset) = number_after("x-ratelimit-reset") {
        return Some(reset.saturating_sub(now_epoch));
    }
    let n = number_after("try again in")?;
    let after = &lower[lower.find("try again in")? + "try again in".len()..];
    let unit = after
        .trim_start()
        .trim_start_matches(|c: char| c.is_ascii_digit());
    Some(if unit.trim_start().starts_with("min") {
        n * 60
    } else {
        n
    })
}

/// Classify why a Dependabot / code-scanning report is unavailable.
///
/// Order: remote → CLI → HTTP status (+ product-disabled prose for 403/404)
/// → unknown. The HTTP code is taken from the already-formatted error string
/// (see [`gh_api_error_message`]), never from the process exit status.
pub(crate) fn classify_github_unavailable(
    is_github_remote: bool,
    cli_present: bool,
    error: Option<&str>,
) -> GithubUnavailableReason {
    if !is_github_remote {
        return GithubUnavailableReason::NotGithubRemote;
    }
    if !cli_present {
        return GithubUnavailableReason::CliMissing;
    }
    let Some(error) = error.map(str::trim).filter(|s| !s.is_empty()) else {
        return GithubUnavailableReason::Unknown;
    };
    let status = http_status_from_gh_text(error);
    let product_disabled = is_product_disabled_message(error);
    match status {
        Some(429) => GithubUnavailableReason::RateLimited,
        Some(403) if is_rate_limit_message(error) => GithubUnavailableReason::RateLimited,
        Some(403) if product_disabled => GithubUnavailableReason::ProductDisabled,
        Some(404) if product_disabled => GithubUnavailableReason::ProductDisabled,
        Some(403) => GithubUnavailableReason::Forbidden,
        Some(_) => GithubUnavailableReason::Transport,
        None if product_disabled => GithubUnavailableReason::ProductDisabled,
        None => GithubUnavailableReason::Unknown,
    }
}

/// Shapes a failing `gh api` invocation into its most useful message: the
/// API's JSON `message` body says *why* Dependabot data is unavailable
/// (missing permission, alerts disabled), while gh's stderr often only names
/// the HTTP status. Both channels are tail-capped so a chatty failure cannot
/// ship megabytes of stderr into a report.
fn gh_api_error_message(output: &CapturedOutput) -> String {
    let parsed = serde_json::from_str::<Value>(output.stdout_text().trim());
    let http = http_status_from_gh_output(output)
        .or_else(|| parsed.as_ref().ok().and_then(json_http_status));
    let stderr = bounded_error(output.stderr_text());
    let mut text = None;
    if let Ok(value) = parsed {
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            if !message.is_empty() {
                text = Some(match http {
                    Some(code) => format!("{message} (HTTP {code})"),
                    None => message.to_string(),
                });
            }
        }
    }
    let mut text = text.unwrap_or_else(|| {
        if stderr.is_empty() {
            format!("gh exited {}", output.status_code)
        } else {
            stderr.clone()
        }
    });
    if is_rate_limit_message(&text) || http == Some(429) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let hint = format!("{stderr} {}", output.stdout_text());
        if let Some(wait) = rate_limit_wait_secs(&hint, now) {
            text.push_str(&format!("; retry in {wait}s"));
        }
    }
    text
}

fn parse_dependabot_alerts(
    text: &str,
    display_limit: usize,
) -> Result<(Vec<DependabotAlertInfo>, bool), String> {
    let value: Value = serde_json::from_str(text.trim())
        .map_err(|error| format!("could not parse gh dependabot output: {error}"))?;
    let rows = value
        .as_array()
        .ok_or("dependabot payload must be an array")?;
    let truncated = rows.len() > display_limit;
    // Sort the full fetched window worst-first BEFORE capping, so the cap
    // drops the least severe alerts instead of an arbitrary slice that can
    // hide a critical advisory behind a run of lows. The fetched window is
    // already bounded server-side by the per_page limit.
    let mut alerts: Vec<DependabotAlertInfo> = rows.iter().map(alert_from_json).collect();
    // GitHub publishes severities lowercase, but rank case-insensitively so a
    // capitalized or future-vocabulary value still sorts by its real tier
    // instead of landing in the unknown bucket that capping drops first.
    alerts.sort_by(|a, b| {
        severity_rank(&a.severity.to_ascii_lowercase())
            .cmp(&severity_rank(&b.severity.to_ascii_lowercase()))
            .then_with(|| a.number.cmp(&b.number))
    });
    alerts.truncate(display_limit);
    Ok((alerts, truncated))
}

fn json_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn path_str(value: &Value, path: &[&str]) -> String {
    json_path(value, path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn alert_from_json(row: &Value) -> DependabotAlertInfo {
    let package = path_str(row, &["dependency", "package", "name"]);
    let advisory_id = path_str(row, &["security_advisory", "ghsa_id"]);
    let summary = path_str(row, &["security_advisory", "summary"]);
    let title = if !summary.is_empty() {
        summary
    } else if !package.is_empty() {
        format!("{package} has a security advisory")
    } else if !advisory_id.is_empty() {
        advisory_id.clone()
    } else {
        "Security advisory".to_string()
    };
    DependabotAlertInfo {
        number: row.get("number").and_then(Value::as_u64).unwrap_or(0),
        package,
        ecosystem: path_str(row, &["dependency", "package", "ecosystem"]),
        manifest_path: path_str(row, &["dependency", "manifest_path"]),
        scope: path_str(row, &["dependency", "scope"]),
        severity: path_str(row, &["security_vulnerability", "severity"]),
        title,
        advisory_id,
        cve_id: path_str(row, &["security_advisory", "cve_id"]),
        vulnerable_range: path_str(row, &["security_vulnerability", "vulnerable_version_range"]),
        first_patched: path_str(
            row,
            &[
                "security_vulnerability",
                "first_patched_version",
                "identifier",
            ],
        ),
        url: path_str(row, &["html_url"]),
        created_at: path_str(row, &["created_at"]),
    }
}

/// Loads open GitHub code scanning alerts via `gh api`.
///
/// Same contract as [`load_dependabot_alerts`]: every condition that prevents
/// the fetch comes back as [`CodeScanningReport`] with `available: false` and
/// an explicit reason. A 403 ("Advanced Security is not enabled") or missing
/// `security_events` scope must never look like "no open alerts".
pub fn load_code_scanning_alerts(repo_path: &str) -> CodeScanningReport {
    load_alert_outcome(repo_path, list_code_scanning_alerts).into()
}

fn list_code_scanning_alerts(
    remote: &GitHubRepoRef,
) -> Result<AlertList<CodeScanningAlertInfo>, CommandError> {
    let endpoint = format!(
        "repos/{}/{}/code-scanning/alerts?state=open",
        remote.owner, remote.name
    );
    let (fetched, next_cursor) = fetch_alerts_worst_first_with_cursor(
        remote,
        &endpoint,
        &[
            "critical", "high", "error", "medium", "warning", "low", "note",
        ],
    )?;
    let (alerts, body_truncated) = parse_code_scanning_alerts(&fetched.text, ALERT_DISPLAY_LIMIT)?;
    let has_more = next_cursor.is_some() || body_truncated;
    let total_count = if !has_more && fetched.partial_tiers.is_empty() {
        Some(alerts.len() as u64)
    } else {
        None
    };
    Ok(AlertList::new(
        alerts,
        body_truncated,
        total_count,
        has_more,
        next_cursor,
        fetched.partial_tiers,
    ))
}

fn list_code_scanning_alerts_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PaginatedSlice<CodeScanningAlertInfo>, CommandError> {
    let limit = page_size.clamp(1, MAX_PAGE_SIZE);
    let mut endpoint = format!(
        "repos/{}/{}/code-scanning/alerts?state=open&per_page={limit}",
        remote.owner, remote.name
    );
    if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
        let valid = validate_pagination_cursor(c)?;
        if valid.chars().all(|ch| ch.is_ascii_digit()) {
            endpoint.push_str("&page=");
            endpoint.push_str(valid);
        } else {
            endpoint.push_str("&after=");
            endpoint.push_str(&percent_encode_query_value(valid));
        }
    } else {
        endpoint.push_str("&page=1");
    }
    let out = capture_gh_api_with_headers(remote, &endpoint, ALERT_FETCH_DEADLINE)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    let raw = out.stdout_text();
    let (headers, body) = split_http_headers_and_body(&raw);
    let next_cursor = headers
        .get("link")
        .and_then(|link| parse_link_next_cursor(link));
    let (alerts, _) = parse_code_scanning_alerts(body, limit)?;
    let has_more = next_cursor.is_some();
    let total_count = if cursor.is_none() && !has_more {
        Some(alerts.len() as u64)
    } else {
        None
    };
    Ok(PaginatedSlice {
        items: alerts,
        total_count,
        has_more,
        next_cursor,
        warning: None,
    })
}

fn parse_code_scanning_alerts(
    text: &str,
    display_limit: usize,
) -> Result<(Vec<CodeScanningAlertInfo>, bool), String> {
    let value: Value = serde_json::from_str(text.trim())
        .map_err(|error| format!("could not parse gh code-scanning output: {error}"))?;
    let rows = value
        .as_array()
        .ok_or("code-scanning payload must be an array")?;
    let truncated = rows.len() > display_limit;
    let mut alerts: Vec<CodeScanningAlertInfo> = rows.iter().map(code_scanning_from_json).collect();
    alerts.sort_by(|a, b| {
        code_scanning_severity_rank(&a.severity)
            .cmp(&code_scanning_severity_rank(&b.severity))
            .then_with(|| a.number.cmp(&b.number))
    });
    alerts.truncate(display_limit);
    Ok((alerts, truncated))
}

/// Maps GitHub code-scanning severity vocab onto [`severity_rank`].
///
/// `security_severity_level` uses Dependabot's ladder. CodeQL `rule.severity`
/// uses `error`/`warning`/`note`/`none` — those must not land in the unknown
/// bucket that capping drops first.
fn code_scanning_severity_rank(severity: &str) -> u8 {
    let key = severity.to_ascii_lowercase();
    match key.as_str() {
        "error" => severity_rank("high"),
        "warning" => severity_rank("medium"),
        "note" => severity_rank("low"),
        other => severity_rank(other),
    }
}

fn path_u64(value: &Value, path: &[&str]) -> u64 {
    json_path(value, path).and_then(Value::as_u64).unwrap_or(0)
}

fn code_scanning_severity(row: &Value) -> String {
    let security = path_str(row, &["rule", "security_severity_level"]);
    if !security.is_empty() {
        security
    } else {
        path_str(row, &["rule", "severity"])
    }
}

fn code_scanning_title(row: &Value) -> String {
    let description = path_str(row, &["rule", "description"]);
    if !description.is_empty() {
        return description;
    }
    let message = path_str(row, &["most_recent_instance", "message", "text"]);
    if !message.is_empty() {
        return message;
    }
    let name = path_str(row, &["rule", "name"]);
    if !name.is_empty() {
        return name;
    }
    let rule_id = path_str(row, &["rule", "id"]);
    if !rule_id.is_empty() {
        return rule_id;
    }
    "Code scanning alert".to_string()
}

fn code_scanning_from_json(row: &Value) -> CodeScanningAlertInfo {
    CodeScanningAlertInfo {
        number: row.get("number").and_then(Value::as_u64).unwrap_or(0),
        rule_id: path_str(row, &["rule", "id"]),
        rule_name: path_str(row, &["rule", "name"]),
        severity: code_scanning_severity(row),
        state: path_str(row, &["state"]),
        tool: path_str(row, &["tool", "name"]),
        tool_version: path_str(row, &["tool", "version"]),
        title: code_scanning_title(row),
        path: path_str(row, &["most_recent_instance", "location", "path"]),
        start_line: path_u64(row, &["most_recent_instance", "location", "start_line"]),
        url: path_str(row, &["html_url"]),
        dismissed_reason: path_str(row, &["dismissed_reason"]),
        created_at: path_str(row, &["created_at"]),
        updated_at: path_str(row, &["updated_at"]),
    }
}

/// The exact argv [`checkout_pull_request`] runs, program name included —
/// the single source both the command gate and the executor render from.
pub fn pr_checkout_argv(remote: &GitHubRepoRef, number: u64) -> Result<Vec<String>, String> {
    // Validate before the gate so a fabricated number is refused without a
    // judged line that could never execute.
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let mut args = vec![
        "gh".to_string(),
        "pr".to_string(),
        "checkout".to_string(),
        number.to_string(),
    ];
    args.extend(gh_repo_flags(remote));
    Ok(args)
}

pub fn checkout_pull_request(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let args = pr_checkout_argv(remote, number)?;
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("gh", &refs, Duration::from_secs(90), Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// Unicode bidirectional-override characters: in titles, labels, and bodies
/// they can visually reorder rendered text around them, so `#12 fixed` or
/// reviewed code snippets can read as something they are not.
const BIDI_OVERRIDE_CHARS: &[char] = &[
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    '\u{2069}',
];

fn is_unsafe_gh_control_or_bidi(c: char, preserve_body_whitespace: bool) -> bool {
    if BIDI_OVERRIDE_CHARS.contains(&c) || crate::alerts::text::is_hidden(c) {
        return true;
    }
    if preserve_body_whitespace {
        c.is_control() && !matches!(c, '\n' | '\r' | '\t')
    } else {
        c.is_control()
    }
}

/// Strips Unicode bidirectional-override/hidden format characters and control
/// characters from inbound GitHub issue/PR titles.
fn sanitize_gh_title(title: &str) -> String {
    title
        .chars()
        .filter(|&c| !is_unsafe_gh_control_or_bidi(c, false))
        .collect()
}

/// Strips Unicode bidirectional-override/hidden format characters and unsafe
/// control characters (keeping `\n`, `\r`, `\t`) from inbound GitHub issue/PR bodies.
fn sanitize_gh_body(body: &str) -> String {
    body.chars()
        .filter(|&c| !is_unsafe_gh_control_or_bidi(c, true))
        .collect()
}

/// The title rule every text payload sent to GitHub shares: non-empty, at
/// most 256 characters, no control characters, no bidi overrides. `subject`
/// names the thing in the error ("Issue", "Pull request").
fn validate_gh_title(subject: &str, title: &str) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err(format!("{subject} title must not be empty"));
    }
    if title.chars().count() > 256 {
        return Err(format!("{subject} title exceeds the 256 character limit"));
    }
    if title.chars().any(|c| c.is_control()) {
        return Err(format!(
            "{subject} title must not contain control characters"
        ));
    }
    if let Some(bidi) = title.chars().find(|c| BIDI_OVERRIDE_CHARS.contains(c)) {
        return Err(format!(
            "{subject} title must not contain the bidirectional override U+{:04X}",
            bidi as u32
        ));
    }
    Ok(())
}

/// The body rule every text payload sent to GitHub shares: at most 64 KiB,
/// no bidi overrides, and no control characters other than the newlines and
/// tabs markdown uses.
fn validate_gh_body(subject: &str, body: &str) -> Result<(), String> {
    if body.len() > 64 * 1024 {
        return Err(format!("{subject} body exceeds the 64 KiB limit"));
    }
    // Newlines and tabs shape markdown; every other control character
    // (NUL included) corrupts argv or rendering and has no legitimate use.
    if let Some(ctrl) = body
        .chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(format!(
            "{subject} body must not contain control characters (found U+{:04X})",
            ctrl as u32
        ));
    }
    if let Some(bidi) = body.chars().find(|c| BIDI_OVERRIDE_CHARS.contains(c)) {
        return Err(format!(
            "{subject} body must not contain the bidirectional override U+{:04X}",
            bidi as u32
        ));
    }
    Ok(())
}

fn validate_issue_label(label: &str) -> Result<Option<String>, String> {
    let label = label.trim();
    if label.is_empty() {
        return Ok(None);
    }
    // A leading '-' makes the label option-shaped: interpolated as
    // `gh issue create … --label <label>`, some CLI parsers read
    // "-inbox" (or worse, "-oProxyCommand=…") as flags rather than as
    // the label's value. Labels are names on GitHub anyway — none begin
    // with '-' — so refuse instead of hoping every parser quotes well.
    if label.starts_with('-') {
        return Err(format!("Issue label '{label}' must not start with '-'"));
    }
    if label.chars().count() > 128 {
        return Err("Issue label exceeds the 128 character limit".into());
    }
    if label
        .chars()
        .any(|c| c.is_control() || BIDI_OVERRIDE_CHARS.contains(&c))
    {
        return Err(format!(
            "Issue label '{label}' must not contain control or bidirectional override characters"
        ));
    }
    Ok(Some(label.to_string()))
}

pub fn validate_issue_payload(title: &str, body: &str, labels: &[String]) -> Result<(), String> {
    validate_gh_title("Issue", title)?;
    validate_gh_body("Issue", body)?;
    if labels.len() > 10 {
        return Err("At most 10 issue labels may be supplied".into());
    }
    for label in labels {
        validate_issue_label(label)?;
    }
    Ok(())
}

/// Where an issue's body travels to `gh`. A body is attacker-sized text (up to
/// 64 KiB) and an argv entry is not: Windows `CreateProcess` caps the whole
/// command line near 32K characters, so a long body belongs in a file.
#[derive(Debug, Clone, Copy)]
pub enum IssueBody<'a> {
    /// `--body <text>`, what the command gate renders and judges.
    Inline(&'a str),
    /// `--body-file <path>`: the caller owns the file and its removal.
    File(&'a Path),
}

/// The exact argv [`create_issue`] runs, program name included — the single
/// source both the command gate and the executor render from.
pub fn issue_create_argv(
    remote: &GitHubRepoRef,
    title: &str,
    body: IssueBody<'_>,
    labels: &[String],
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "issue".to_string(),
        "create".to_string(),
        "--title".to_string(),
        title.trim().to_string(),
    ];
    match body {
        IssueBody::Inline(text) => {
            args.push("--body".to_string());
            args.push(text.to_string());
        }
        IssueBody::File(path) => {
            args.push("--body-file".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
    }
    for label in labels
        .iter()
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
    {
        args.push("--label".to_string());
        args.push(label.to_string());
    }
    args.extend(gh_repo_flags(remote));
    args
}

pub fn create_issue(
    repo_path: &str,
    remote: &GitHubRepoRef,
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<String, CommandError> {
    validate_issue_payload(title, body, labels)?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }

    let args = issue_create_argv(remote, title, IssueBody::Inline(body), labels);
    let refs: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("gh", &refs, Duration::from_secs(90), Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhMutationOutcome {
    Applied(IssueDetail),
    DefinitiveFailure { message: String, retryable: bool },
    Uncertain { message: String },
}

fn parse_issue_number_from_url(output: &str) -> Option<u64> {
    for token in output.split_whitespace().rev() {
        let trimmed = token.trim_end_matches(&['/', '.', ','][..]);
        if let Some((_, tail)) = trimmed.rsplit_once("/issues/") {
            if let Ok(number) = tail.parse::<u64>() {
                if number > 0 {
                    return Some(number);
                }
            }
        }
    }
    None
}

fn classify_gh_mutation_error(err: &CommandError) -> GhMutationOutcome {
    let message = bounded_error(err.message().to_string());
    if err.origin() == Some(crate::ipc_error::IpcErrorKind::DeferredUnderLoad) {
        return GhMutationOutcome::DefinitiveFailure {
            message,
            retryable: true,
        };
    }
    match RunError::classify(err.message()) {
        RunError::Timeout => GhMutationOutcome::Uncertain { message },
        RunError::Deferred | RunError::SlotWaitTimeout => GhMutationOutcome::DefinitiveFailure {
            message,
            retryable: true,
        },
        RunError::SpawnNotFound | RunError::SpawnFailed => GhMutationOutcome::DefinitiveFailure {
            message,
            retryable: false,
        },
        RunError::Other => {
            let unavailable = classify_github_unavailable(true, true, Some(err.message()));
            match unavailable {
                GithubUnavailableReason::RateLimited => GhMutationOutcome::DefinitiveFailure {
                    message,
                    retryable: true,
                },
                GithubUnavailableReason::Forbidden
                | GithubUnavailableReason::ProductDisabled
                | GithubUnavailableReason::NotGithubRemote
                | GithubUnavailableReason::CliMissing => GhMutationOutcome::DefinitiveFailure {
                    message,
                    retryable: false,
                },
                GithubUnavailableReason::Transport | GithubUnavailableReason::Unknown => {
                    let lower = err.message().to_ascii_lowercase();
                    let status = http_status_from_gh_text(err.message());
                    if status == Some(429)
                        || is_rate_limit_message(err.message())
                        || lower.contains("secondary rate")
                    {
                        return GhMutationOutcome::DefinitiveFailure {
                            message,
                            retryable: true,
                        };
                    }
                    if matches!(status, Some(400 | 401 | 403 | 404 | 422))
                        || lower.contains("validation failed")
                        || lower.contains("not found")
                        || lower.contains("could not resolve")
                        || lower.contains("unknown label")
                        || lower.contains("must not ")
                        || lower.contains("exceeds the ")
                    {
                        return GhMutationOutcome::DefinitiveFailure {
                            message,
                            retryable: false,
                        };
                    }
                    GhMutationOutcome::Uncertain { message }
                }
            }
        }
    }
}

pub fn issue_edit_argv(
    remote: &GitHubRepoRef,
    number: u64,
    title: Option<&str>,
    body: Option<&str>,
    add_labels: &[String],
    remove_labels: &[String],
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "issue".to_string(),
        "edit".to_string(),
        number.to_string(),
    ];
    if let Some(title) = title {
        args.push("--title".to_string());
        args.push(title.trim().to_string());
    }
    if let Some(body) = body {
        args.push("--body".to_string());
        args.push(body.to_string());
    }
    for label in add_labels
        .iter()
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
    {
        args.push("--add-label".to_string());
        args.push(label.to_string());
    }
    for label in remove_labels
        .iter()
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
    {
        args.push("--remove-label".to_string());
        args.push(label.to_string());
    }
    args.extend(gh_repo_flags(remote));
    args
}

pub fn issue_state_argv(remote: &GitHubRepoRef, number: u64, state: &str) -> Option<Vec<String>> {
    let sub = match state {
        "closed" => "close",
        "open" => "reopen",
        _ => return None,
    };
    let mut args = vec![
        "gh".to_string(),
        "issue".to_string(),
        sub.to_string(),
        number.to_string(),
    ];
    args.extend(gh_repo_flags(remote));
    Some(args)
}

/// What an outbox create or update writes to an issue, borrowed from the
/// outbox entry's payload. One value carries the four fields from the entry
/// through the transport to `gh`, so they cannot be passed out of order.
#[derive(Debug, Clone, Copy)]
pub struct IssueContent<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub state: &'a str,
    pub labels: &'a [String],
}

pub fn execute_outbox_create_issue(
    repo_path: &str,
    remote: &GitHubRepoRef,
    content: IssueContent<'_>,
    idempotency_key: &str,
) -> GhMutationOutcome {
    let IssueContent {
        title,
        body,
        state,
        labels,
    } = content;
    if !matches!(state, "open" | "closed") {
        return GhMutationOutcome::DefinitiveFailure {
            message: format!("Issue state must be open or closed (got {state})"),
            retryable: false,
        };
    }
    if let Err(err) = validate_outbox_idempotency_key(idempotency_key) {
        return GhMutationOutcome::DefinitiveFailure {
            message: err,
            retryable: false,
        };
    }
    let marker = outbox_marker(idempotency_key);
    let marked_body = if body.is_empty() {
        marker.clone()
    } else {
        format!("{body}\n\n{marker}")
    };
    if let Err(err) = validate_issue_payload(title, &marked_body, labels) {
        return GhMutationOutcome::DefinitiveFailure {
            message: err,
            retryable: false,
        };
    }
    let repo = match validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(err) => {
            return GhMutationOutcome::DefinitiveFailure {
                message: err.into_message(),
                retryable: false,
            }
        }
    };
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return GhMutationOutcome::DefinitiveFailure {
            message: reason,
            retryable: false,
        };
    }

    let created = match create_issue(repo_path, remote, title, &marked_body, labels) {
        Ok(out) => out,
        Err(err) => return classify_gh_mutation_error(&err),
    };
    let number = match parse_issue_number_from_url(&created) {
        Some(n) => n,
        None => match find_issue_by_marker(repo_path, remote, idempotency_key) {
            Ok(Some(found)) => found.number,
            _ => {
                return GhMutationOutcome::Uncertain {
                    message: format!(
                        "gh issue create did not report an issue URL and marker lookup was inconclusive: {}",
                        bounded_error(created)
                    ),
                }
            }
        },
    };
    if state == "closed" {
        if let Some(close_args) = issue_state_argv(remote, number, "closed") {
            let refs: Vec<&str> = close_args.iter().skip(1).map(String::as_str).collect();
            if let Err(err) = run_command_in("gh", &refs, Duration::from_secs(45), Some(&repo)) {
                return GhMutationOutcome::Uncertain {
                    message: format!(
                        "Issue #{number} was created, but closing it failed: {}",
                        bounded_error(err.message().to_string())
                    ),
                };
            }
        }
    }
    match view_issue(repo_path, remote, number) {
        Ok(detail) => GhMutationOutcome::Applied(detail),
        Err(err) => GhMutationOutcome::Uncertain {
            message: format!(
                "Issue #{number} was created, but reading its final state failed: {}",
                bounded_error(err.message().to_string())
            ),
        },
    }
}

pub fn execute_outbox_update_issue(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
    fields: &[String],
    content: IssueContent<'_>,
    current_remote: Option<&IssueDetail>,
) -> GhMutationOutcome {
    let IssueContent {
        title,
        body,
        state,
        labels,
    } = content;
    if number == 0 {
        return GhMutationOutcome::DefinitiveFailure {
            message: "Invalid issue number".into(),
            retryable: false,
        };
    }
    let want_title = fields.iter().any(|f| f == "title");
    let want_body = fields.iter().any(|f| f == "body");
    let want_state = fields.iter().any(|f| f == "state");
    let want_labels = fields.iter().any(|f| f == "labels");
    if want_title {
        if let Err(err) = validate_gh_title("Issue", title) {
            return GhMutationOutcome::DefinitiveFailure {
                message: err,
                retryable: false,
            };
        }
    }
    if want_body {
        if let Err(err) = validate_gh_body("Issue", body) {
            return GhMutationOutcome::DefinitiveFailure {
                message: err,
                retryable: false,
            };
        }
    }
    if want_state && !matches!(state, "open" | "closed") {
        return GhMutationOutcome::DefinitiveFailure {
            message: format!("Issue state must be open or closed (got {state})"),
            retryable: false,
        };
    }
    let mut normalized_labels = Vec::new();
    if want_labels {
        if labels.len() > 10 {
            return GhMutationOutcome::DefinitiveFailure {
                message: "At most 10 issue labels may be supplied".into(),
                retryable: false,
            };
        }
        for raw in labels {
            match validate_issue_label(raw) {
                Ok(Some(clean)) => {
                    if !normalized_labels.contains(&clean) {
                        normalized_labels.push(clean);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    return GhMutationOutcome::DefinitiveFailure {
                        message: err,
                        retryable: false,
                    }
                }
            }
        }
    }
    let repo = match validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(err) => {
            return GhMutationOutcome::DefinitiveFailure {
                message: err.into_message(),
                retryable: false,
            }
        }
    };
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return GhMutationOutcome::DefinitiveFailure {
            message: reason,
            retryable: false,
        };
    }

    let fetched_remote = if (want_labels || want_state) && current_remote.is_none() {
        match view_issue(repo_path, remote, number) {
            Ok(detail) => Some(detail),
            Err(err) => return classify_gh_mutation_error(&err),
        }
    } else {
        None
    };
    let remote_detail = current_remote.or(fetched_remote.as_ref());

    let (add_labels, remove_labels) = if want_labels {
        let existing = remote_detail
            .map(|detail| detail.labels.clone())
            .unwrap_or_default();
        let add: Vec<String> = normalized_labels
            .iter()
            .filter(|label| !existing.contains(label))
            .cloned()
            .collect();
        let remove: Vec<String> = existing
            .into_iter()
            .filter(|label| !normalized_labels.contains(label))
            .collect();
        (add, remove)
    } else {
        (Vec::new(), Vec::new())
    };

    if want_title || want_body || !add_labels.is_empty() || !remove_labels.is_empty() {
        let edit_args = issue_edit_argv(
            remote,
            number,
            want_title.then_some(title),
            want_body.then_some(body),
            &add_labels,
            &remove_labels,
        );
        let refs: Vec<&str> = edit_args.iter().skip(1).map(String::as_str).collect();
        if let Err(err) = run_command_in("gh", &refs, Duration::from_secs(90), Some(&repo)) {
            return classify_gh_mutation_error(&err);
        }
    }

    if want_state {
        let needs_state_change = remote_detail
            .map(|detail| detail.state != state)
            .unwrap_or(true);
        if needs_state_change {
            if let Some(state_args) = issue_state_argv(remote, number, state) {
                let refs: Vec<&str> = state_args.iter().skip(1).map(String::as_str).collect();
                if let Err(err) = run_command_in("gh", &refs, Duration::from_secs(45), Some(&repo))
                {
                    return classify_gh_mutation_error(&err);
                }
            }
        }
    }

    match view_issue(repo_path, remote, number) {
        Ok(detail) => GhMutationOutcome::Applied(detail),
        Err(err) => GhMutationOutcome::Uncertain {
            message: format!(
                "Issue #{number} update ran, but reading its final state failed: {}",
                bounded_error(err.message().to_string())
            ),
        },
    }
}

/// One commit on a pull request, from `gh pr view --json commits`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCommit {
    pub oid: String,
    pub message_headline: String,
    pub author: String,
    pub committed_at: String,
}

/// One CI check row from `statusCheckRollup` (`CheckRun` or `StatusContext`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCheck {
    pub name: String,
    pub workflow_name: String,
    /// Normalized check status: `failure`, `pending`, `success`, `neutral`, or `unknown`.
    pub status: String,
    /// Raw uppercase conclusion/state from GitHub (e.g. `FAILURE`, `SUCCESS`, `IN_PROGRESS`).
    pub conclusion: String,
    pub url: String,
    /// Parsed GitHub Actions run ID when `url` points to an Actions run; `None` for external checks.
    pub run_id: Option<u64>,
    /// Parsed GitHub Actions job ID when `url` points to `.../actions/runs/<run>/job/<job>`;
    /// lets the UI open the job step inspector without an extra listing round trip.
    #[serde(default)]
    pub job_id: Option<u64>,
}

/// One top-level pull request conversation comment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestComment {
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

/// One submitted pull request review summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReview {
    pub author: String,
    /// GitHub review state (e.g. `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`).
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub url: String,
}

/// One pull request in detail, from `gh pr view`: what a reader needs before
/// reviewing or merging it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDetail {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    /// The head commit as gh saw it. A merge passes it back as
    /// `--match-head-commit`, so a push after the reader looked refuses the
    /// merge instead of merging commits nobody reviewed here.
    pub head_oid: String,
    pub body: String,
    /// True when `body` was cut at [`PR_BODY_DISPLAY_BYTES`].
    pub body_truncated: bool,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    /// GitHub's MERGEABLE / CONFLICTING / UNKNOWN.
    pub mergeable: String,
    /// GitHub's mergeStateStatus (CLEAN, BLOCKED, BEHIND, DIRTY, ...).
    pub merge_state: String,
    pub review_decision: String,
    pub ci_status: String,
    #[serde(default)]
    pub commits: Vec<PullRequestCommit>,
    /// Individual CI checks parsed from `statusCheckRollup`, bounded by [`MAX_PR_CHECKS_DISPLAY`].
    #[serde(default)]
    pub checks: Vec<PullRequestCheck>,
    /// True when more checks exist than [`MAX_PR_CHECKS_DISPLAY`] kept.
    #[serde(default)]
    pub checks_truncated: bool,
    /// Most recent top-level PR comments, bounded by [`MAX_PR_COMMENTS_DISPLAY`].
    #[serde(default)]
    pub comments: Vec<PullRequestComment>,
    /// True when older PR comments were omitted past [`MAX_PR_COMMENTS_DISPLAY`].
    #[serde(default)]
    pub comments_truncated: bool,
    /// Most recent PR reviews, bounded by [`MAX_PR_REVIEWS_DISPLAY`].
    #[serde(default)]
    pub reviews: Vec<PullRequestReview>,
    /// True when older PR reviews were omitted past [`MAX_PR_REVIEWS_DISPLAY`].
    #[serde(default)]
    pub reviews_truncated: bool,
}

/// How much of a pull request's description the detail view carries.
pub const PR_BODY_DISPLAY_BYTES: usize = 16 * 1024;
/// Upper bound on individual checks returned for one pull request.
pub const MAX_PR_CHECKS_DISPLAY: usize = 50;
/// Upper bound on recent top-level comments returned for one pull request.
pub const MAX_PR_COMMENTS_DISPLAY: usize = 20;
/// Upper bound on recent submitted reviews returned for one pull request.
pub const MAX_PR_REVIEWS_DISPLAY: usize = 20;
/// Byte cap for each individual comment or review body in the overview.
pub const PR_COMMENT_DISPLAY_BYTES: usize = 4 * 1024;

#[derive(Debug, Deserialize)]
struct GhPrComment {
    author: Option<GhAuthor>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    url: String,
}

#[derive(Debug, Deserialize)]
struct GhPrReview {
    author: Option<GhAuthor>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    body: String,
    #[serde(rename = "submittedAt", default)]
    submitted_at: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhCommitAuthor {
    #[serde(default)]
    login: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhPullRequestCommit {
    #[serde(default)]
    oid: String,
    #[serde(rename = "messageHeadline", default)]
    message_headline: String,
    #[serde(rename = "committedDate", default)]
    committed_date: String,
    #[serde(default)]
    authors: Vec<GhCommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GhPullRequestDetail {
    number: u64,
    title: String,
    state: String,
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    author: Option<GhAuthor>,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(rename = "changedFiles", default)]
    changed_files: u64,
    #[serde(default)]
    mergeable: String,
    #[serde(rename = "mergeStateStatus", default)]
    merge_state_status: String,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<Value>,
    #[serde(default)]
    commits: Vec<GhPullRequestCommit>,
    #[serde(default)]
    comments: Option<Vec<GhPrComment>>,
    #[serde(default)]
    reviews: Option<Vec<GhPrReview>>,
}

/// The `gh pr view` arguments for one pull request. Every field name is from
/// `gh pr view --json` with no value (gh 2.102.0), which prints the valid set;
/// `scripts/gh-json-fields-contract.test.ts` pins both directions.
fn pr_view_leading_args(number: &str) -> Vec<&str> {
    vec![
        "pr",
        "view",
        number,
        "--json",
        "number,title,state,url,isDraft,author,headRefName,baseRefName,headRefOid,body,additions,deletions,changedFiles,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,commits,comments,reviews",
    ]
}

/// Truncates `text` to at most `max_bytes` on a UTF-8 character boundary.
fn cap_utf8_prefix(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (text[..cut].to_string(), true)
}

/// Extracts a positive GitHub Actions run ID from a check `detailsUrl` / `targetUrl`
/// matching `.../actions/runs/<run_id>` (optionally followed by `/`, `?`, or `#`).
/// External checks without an Actions run path return `None`.
pub(crate) fn extract_actions_run_id(url: &str) -> Option<u64> {
    let marker = "/actions/runs/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let digits_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return None;
    }
    let trailing = rest.as_bytes().get(digits_end).copied();
    if !matches!(trailing, None | Some(b'/') | Some(b'?') | Some(b'#')) {
        return None;
    }
    let id = rest[..digits_end].parse::<u64>().ok()?;
    (id > 0).then_some(id)
}

fn normalize_check_status(raw_state: &str) -> &'static str {
    if raw_state.is_empty() {
        "unknown"
    } else if check_state_is_failure(raw_state) {
        "failure"
    } else if check_state_is_pending(raw_state) {
        "pending"
    } else if matches!(raw_state, "SUCCESS" | "COMPLETED") {
        "success"
    } else if matches!(raw_state, "NEUTRAL" | "SKIPPED") {
        "neutral"
    } else {
        "unknown"
    }
}

fn check_sort_rank(status: &str) -> u8 {
    match status {
        "failure" => 0,
        "pending" => 1,
        "unknown" => 2,
        "success" => 3,
        _ => 4,
    }
}

/// Parses `statusCheckRollup` into individual check rows, prioritizing failing
/// and pending checks before capping at [`MAX_PR_CHECKS_DISPLAY`].
fn parse_pr_checks(value: &Option<Value>) -> (Vec<PullRequestCheck>, bool) {
    let Some(v) = value else {
        return (Vec::new(), false);
    };
    let raw_items = match v {
        Value::Array(items) => items.as_slice(),
        other => std::slice::from_ref(other),
    };
    let mut parsed: Vec<PullRequestCheck> = raw_items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            // Check and workflow labels are remote, untrusted text: strip ANSI,
            // bidi and control characters and scrub secrets before display.
            let name = obj
                .get("name")
                .or_else(|| obj.get("context"))
                .and_then(Value::as_str)
                .map(ci_watch_playbook::sanitize_inline_label)
                .unwrap_or_default();
            let workflow_name = obj
                .get("workflowName")
                .and_then(Value::as_str)
                .map(ci_watch_playbook::sanitize_inline_label)
                .unwrap_or_default();
            let raw_state = obj
                .get("state")
                .or_else(|| obj.get("conclusion"))
                .or_else(|| obj.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            let url = sanitize_external_url(
                obj.get("detailsUrl")
                    .or_else(|| obj.get("targetUrl"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            let status = normalize_check_status(&raw_state).to_string();
            let run_id = extract_actions_run_id(&url);
            let job_id = run_id.and(parse_actions_ids_from_url(&url).1);
            let display_name = if name.is_empty() {
                if !workflow_name.is_empty() {
                    workflow_name.clone()
                } else {
                    "Unnamed check".to_string()
                }
            } else {
                name
            };
            Some(PullRequestCheck {
                name: display_name,
                workflow_name,
                status,
                conclusion: raw_state,
                url,
                run_id,
                job_id,
            })
        })
        .collect();

    parsed.sort_by_key(|check| check_sort_rank(&check.status));
    let truncated = parsed.len() > MAX_PR_CHECKS_DISPLAY;
    if truncated {
        parsed.truncate(MAX_PR_CHECKS_DISPLAY);
    }
    (parsed, truncated)
}

/// Keeps only http(s) links from remote PR data; anything else (for example
/// `javascript:`) is blanked so the UI never renders it as a clickable link.
fn sanitize_external_url(raw: &str) -> String {
    let cleaned = ci_watch_playbook::sanitize_inline_label(raw);
    if cleaned.starts_with("https://") || cleaned.starts_with("http://") {
        cleaned
    } else {
        String::new()
    }
}

fn parse_pr_comments(raw: Vec<GhPrComment>) -> (Vec<PullRequestComment>, bool) {
    let mut items: Vec<PullRequestComment> = raw
        .into_iter()
        .map(|comment| {
            let clean_body = sanitize_gh_body(&comment.body);
            let (body, _) =
                ci_watch_playbook::sanitize_remote_feedback(&clean_body, PR_COMMENT_DISPLAY_BYTES);
            PullRequestComment {
                author: comment
                    .author
                    .map(|a| sanitize_gh_title(&a.login))
                    .unwrap_or_default(),
                body,
                created_at: comment.created_at,
                url: sanitize_external_url(&comment.url),
            }
        })
        .collect();
    let truncated = items.len() > MAX_PR_COMMENTS_DISPLAY;
    if truncated {
        let drop_count = items.len() - MAX_PR_COMMENTS_DISPLAY;
        items.drain(..drop_count);
    }
    (items, truncated)
}

fn parse_pr_reviews(raw: Vec<GhPrReview>) -> (Vec<PullRequestReview>, bool) {
    let mut items: Vec<PullRequestReview> = raw
        .into_iter()
        .filter_map(|review| {
            let state = review.state.trim().to_ascii_uppercase();
            if state == "PENDING" {
                return None;
            }
            let clean_body = sanitize_gh_body(&review.body);
            // GitHub creates empty `COMMENTED` review wrappers around inline diff
            // threads; omit them from top-level Recent discussion to avoid blank rows.
            if state == "COMMENTED" && clean_body.trim().is_empty() {
                return None;
            }
            let (body, _) =
                ci_watch_playbook::sanitize_remote_feedback(&clean_body, PR_COMMENT_DISPLAY_BYTES);
            let submitted_at = if !review.submitted_at.is_empty() {
                review.submitted_at
            } else {
                review.created_at
            };
            Some(PullRequestReview {
                author: review
                    .author
                    .map(|a| sanitize_gh_title(&a.login))
                    .unwrap_or_default(),
                state,
                body,
                submitted_at,
                url: sanitize_external_url(&review.url),
            })
        })
        .collect();
    let truncated = items.len() > MAX_PR_REVIEWS_DISPLAY;
    if truncated {
        let drop_count = items.len() - MAX_PR_REVIEWS_DISPLAY;
        items.drain(..drop_count);
    }
    (items, truncated)
}

fn parse_pr_view(stdout: &[u8]) -> Result<PullRequestDetail, String> {
    let pr: GhPullRequestDetail = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request detail: {e}"))?;
    let clean_body = sanitize_gh_body(&pr.body);
    let (body, body_truncated) = cap_utf8_prefix(&clean_body, PR_BODY_DISPLAY_BYTES);
    let ci_status = summarize_checks(&pr.status_check_rollup);
    let (checks, checks_truncated) = parse_pr_checks(&pr.status_check_rollup);
    let (comments, comments_truncated) = parse_pr_comments(pr.comments.unwrap_or_default());
    let (reviews, reviews_truncated) = parse_pr_reviews(pr.reviews.unwrap_or_default());
    let commits = pr
        .commits
        .into_iter()
        .filter(|c| !c.oid.trim().is_empty())
        .map(|c| {
            let author = c
                .authors
                .into_iter()
                .find_map(|a| {
                    let login = a.login.trim();
                    if !login.is_empty() {
                        return Some(login.to_string());
                    }
                    let name = a.name.trim();
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                    None
                })
                .unwrap_or_default();
            PullRequestCommit {
                oid: c.oid.trim().to_string(),
                message_headline: sanitize_gh_title(&c.message_headline),
                author,
                committed_at: c.committed_date,
            }
        })
        .collect();
    Ok(PullRequestDetail {
        number: pr.number,
        title: sanitize_gh_title(&pr.title),
        state: pr.state,
        url: pr.url,
        is_draft: pr.is_draft,
        author: pr
            .author
            .map(|a| sanitize_gh_title(&a.login))
            .unwrap_or_default(),
        head_ref: pr.head_ref_name,
        base_ref: pr.base_ref_name,
        head_oid: pr.head_ref_oid,
        body,
        body_truncated,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        mergeable: pr.mergeable,
        merge_state: pr.merge_state_status,
        review_decision: pr.review_decision.unwrap_or_default(),
        ci_status,
        commits,
        checks,
        checks_truncated,
        comments,
        comments_truncated,
        reviews,
        reviews_truncated,
    })
}

/// Reads one pull request with `gh pr view`. Read-only, like the listings.
pub fn view_pull_request(repo_path: &str, number: u64) -> Result<PullRequestDetail, CommandError> {
    view_pull_request_for_remote(repo_path, number, None)
}

/// Reads one pull request with `gh pr view` targeting `remote_name` (or default).
pub fn view_pull_request_for_remote(
    repo_path: &str,
    number: u64,
    remote_name: Option<&str>,
) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = resolve_github_remote(repo_path, remote_name)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?
        .github;
    let number = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_view_leading_args(&number),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    parse_pr_view(&stdout).map_err(CommandError::from)
}

/// Cap on inline pull request unified-diff payloads returned to the WebView.
pub const MAX_PR_DIFF_BYTES: usize = 512 * 1024;

/// Unified diff payload for one pull request (`gh pr diff`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDiff {
    pub number: u64,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

/// Pure argv builder for `gh pr diff <number> --color=never`.
pub fn pr_diff_leading_args(number: &str) -> [&str; 4] {
    ["pr", "diff", number, "--color=never"]
}

/// Parses and safely bounds raw `gh pr diff` output on a UTF-8 line boundary.
pub fn parse_pr_diff(number: u64, raw: &str) -> PullRequestDiff {
    let total_bytes = raw.len();
    if total_bytes <= MAX_PR_DIFF_BYTES {
        return PullRequestDiff {
            number,
            patch: raw.to_string(),
            truncated: false,
            total_bytes,
        };
    }
    let mut end = MAX_PR_DIFF_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    PullRequestDiff {
        number,
        patch: raw[..line_cut].to_string(),
        truncated: true,
        total_bytes,
    }
}

/// Streams `gh pr diff <number> --color=never` stdout directly into the bounded
/// [`diff_cache::PrDiffIndexCache`] without buffering the full diff string or
/// truncating files past 512 KB.
pub fn get_or_index_pr_diff(
    repo_path: &str,
    number: u64,
    head_oid: &str,
    remote_name: Option<&str>,
    cache: &diff_cache::PrDiffIndexCache,
) -> Result<std::sync::Arc<diff_cache::IndexedPrDiff>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let trimmed_oid = head_oid.trim().to_string();
    // An empty head OID cannot tell a pushed PR from the cached one, so it
    // bypasses the cache in both directions.
    let cacheable = !trimmed_oid.is_empty();
    let cache_key = diff_cache::PrDiffCacheKey::new(repo_path, number, &trimmed_oid);
    if cacheable {
        if let Some(hit) = cache.get(&cache_key) {
            return Ok(hit);
        }
    }

    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = resolve_github_remote(repo_path, remote_name)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?
        .github;
    let num_str = number.to_string();
    let args = gh_argv(&remote, &pr_diff_leading_args(&num_str));
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();

    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = build_capture_command(
        "gh",
        &arg_refs,
        Some(&repo),
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    let mut child = spawn_streaming(&mut cmd, "gh", Duration::from_secs(120))?;
    // Close stdin so `gh` never blocks waiting for interactive input.
    let _ = child.take_stdin();

    let stdout = child
        .take_stdout()
        .ok_or_else(|| CommandError::plain("Failed to capture gh pr diff stdout pipe"))?;
    let stderr = child.take_stderr();

    let stderr_handle = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        if let Some(err_pipe) = stderr {
            let _ = err_pipe
                .take((MAX_GH_ERROR_BYTES.saturating_mul(2)) as u64)
                .read_to_end(&mut buf);
        }
        buf
    });

    let index_result = diff_cache::index_diff_reader(number, trimmed_oid, stdout);
    let status = child
        .wait_and_reap()
        .map_err(|e| CommandError::plain(format!("Failed waiting for gh pr diff: {e}")))?;
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    if !status.success() {
        let stderr_text = bounded_error(String::from_utf8_lossy(&stderr_bytes).trim().to_string());
        if stderr_text.is_empty() {
            return Err(format!("gh pr diff failed with status {}", status).into());
        }
        return Err(stderr_text.into());
    }

    let indexed = std::sync::Arc::new(index_result.map_err(CommandError::from)?);
    if cacheable {
        cache.insert(cache_key, std::sync::Arc::clone(&indexed));
    }
    Ok(indexed)
}

/// Thin compatibility wrapper over [`PrDiffIndexCache`] for callers expecting
/// the legacy single-string [`PullRequestDiff`] payload. `head_oid` keys the
/// cache entry; without one the diff is streamed fresh and not cached, so a
/// pushed PR never serves a stale diff.
pub fn fetch_pull_request_diff_cached(
    repo_path: &str,
    number: u64,
    head_oid: Option<&str>,
    remote_name: Option<&str>,
    cache: &diff_cache::PrDiffIndexCache,
) -> Result<PullRequestDiff, CommandError> {
    let indexed = get_or_index_pr_diff(
        repo_path,
        number,
        head_oid.unwrap_or(""),
        remote_name,
        cache,
    )?;
    indexed.read_legacy_diff().map_err(CommandError::from)
}

/// Fetches the unified diff for one pull request via `gh pr diff`. Read-only.
pub fn fetch_pull_request_diff(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    fetch_pull_request_diff_for_remote(repo_path, number, None)
}

/// Fetches the unified diff for one pull request via `gh pr diff` targeting
/// `remote_name` (or default).
pub fn fetch_pull_request_diff_for_remote(
    repo_path: &str,
    number: u64,
    remote_name: Option<&str>,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = resolve_github_remote(repo_path, remote_name)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?
        .github;
    let num_str = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_diff_leading_args(&num_str),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    let patch = String::from_utf8_lossy(&stdout);
    Ok(parse_pr_diff(number, &patch))
}

/// One comment inside a GitHub pull request review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewComment {
    pub id: String,
    pub database_id: Option<u64>,
    pub author: String,
    pub avatar_url: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

/// One GitHub pull request review thread from GraphQL `reviewThreads`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    /// `"LEFT"` or `"RIGHT"`.
    pub side: PrReviewCommentSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestReviewComment>,
}

/// Review threads payload for one pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewThreads {
    pub number: u64,
    pub threads: Vec<PullRequestReviewThread>,
}

#[derive(Deserialize)]
struct GhReviewThreadsResponse {
    data: Option<GhReviewThreadsData>,
    #[serde(default)]
    errors: Vec<GhGraphqlError>,
}

#[derive(Deserialize)]
struct GhGraphqlError {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct GhReviewThreadsData {
    repository: Option<GhReviewThreadsRepo>,
}

#[derive(Deserialize)]
struct GhReviewThreadsRepo {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GhReviewThreadsPr>,
}

#[derive(Deserialize)]
struct GhReviewThreadsPr {
    #[serde(rename = "reviewThreads")]
    review_threads: Option<GhReviewThreadsConnection>,
}

#[derive(Deserialize)]
struct GhReviewThreadsConnection {
    #[serde(default)]
    nodes: Vec<Option<GhReviewThreadNode>>,
}

#[derive(Deserialize)]
struct GhReviewThreadNode {
    #[serde(default)]
    id: String,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    #[serde(rename = "isOutdated", default)]
    is_outdated: bool,
    #[serde(default)]
    path: String,
    line: Option<u32>,
    #[serde(rename = "originalLine")]
    original_line: Option<u32>,
    #[serde(rename = "diffSide")]
    diff_side: Option<String>,
    comments: Option<GhReviewCommentsConnection>,
}

#[derive(Deserialize)]
struct GhReviewCommentsConnection {
    #[serde(default)]
    nodes: Vec<Option<GhReviewCommentNode>>,
}

#[derive(Deserialize)]
struct GhReviewCommentNode {
    #[serde(default)]
    id: String,
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    url: String,
    author: Option<GhReviewCommentAuthor>,
}

#[derive(Deserialize)]
struct GhReviewCommentAuthor {
    #[serde(default)]
    login: String,
    #[serde(rename = "avatarUrl", default)]
    avatar_url: String,
}

/// GraphQL query for lazily loading pull request review threads.
/// `number` is a validated positive integer; `$owner` and `$name` are bound
/// through [`gh_graphql_args`].
pub fn pr_review_threads_query(number: u64) -> String {
    format!(
        "query($owner: String!, $name: String!) {{\
          repository(owner: $owner, name: $name) {{\
            pullRequest(number: {number}) {{\
              reviewThreads(first: 100) {{\
                nodes {{\
                  id\
                  isResolved\
                  isOutdated\
                  path\
                  line\
                  originalLine\
                  diffSide\
                  comments(first: 50) {{\
                    nodes {{\
                      id\
                      databaseId\
                      body\
                      createdAt\
                      url\
                      author {{ login avatarUrl }}\
                    }}\
                  }}\
                }}\
              }}\
            }}\
          }}\
        }}"
    )
}

/// Parses a GitHub GraphQL `reviewThreads` response into normalized threads.
pub fn parse_pr_review_threads(
    number: u64,
    stdout: &[u8],
) -> Result<PullRequestReviewThreads, String> {
    let parsed: GhReviewThreadsResponse = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub review threads: {e}"))?;
    if !parsed.errors.is_empty() && parsed.data.is_none() {
        let msg = parsed
            .errors
            .into_iter()
            .map(|e| e.message)
            .filter(|m| !m.trim().is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(if msg.is_empty() {
            "GitHub GraphQL returned an error while loading review threads".into()
        } else {
            msg
        });
    }
    let nodes = parsed
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_request)
        .and_then(|p| p.review_threads)
        .map(|c| c.nodes)
        .unwrap_or_default();

    let mut threads = Vec::with_capacity(nodes.len());
    for node in nodes.into_iter().flatten() {
        if node.id.trim().is_empty() {
            continue;
        }
        let side = match node.diff_side.as_deref() {
            Some("LEFT") => PrReviewCommentSide::Left,
            _ => PrReviewCommentSide::Right,
        };
        let comments = node
            .comments
            .map(|c| c.nodes)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(|c| PullRequestReviewComment {
                id: c.id,
                database_id: c.database_id,
                author: c
                    .author
                    .as_ref()
                    .map(|a| a.login.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "ghost".to_string()),
                avatar_url: c.author.map(|a| a.avatar_url).unwrap_or_default(),
                body: sanitize_gh_body(&c.body),
                created_at: c.created_at,
                url: c.url,
            })
            .collect();
        threads.push(PullRequestReviewThread {
            id: node.id,
            path: node.path,
            line: node.line,
            original_line: node.original_line,
            side,
            is_resolved: node.is_resolved,
            is_outdated: node.is_outdated,
            comments,
        });
    }
    Ok(PullRequestReviewThreads { number, threads })
}

/// Fetches pull request review threads lazily via `gh api graphql`. Read-only.
pub fn fetch_pull_request_review_threads(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestReviewThreads, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let query = pr_review_threads_query(number);
    let out = capture_gh_graphql(&remote, &query, Duration::from_secs(45))?;
    if !out.success {
        let stdout = out.stdout_text();
        if let Ok(val) = serde_json::from_str::<Value>(stdout.trim()) {
            if val.get("errors").is_some() {
                return parse_pr_review_threads(number, stdout.as_bytes())
                    .map_err(CommandError::from);
            }
        }
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    parse_pr_review_threads(number, &out.stdout).map_err(CommandError::from)
}

/// An outward-facing action on an existing GitHub pull request review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrThreadAction {
    Reply { thread_id: String, body: String },
    Resolve { thread_id: String },
    Unresolve { thread_id: String },
}

fn validate_graphql_node_id(id: &str) -> Result<&str, CommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("Invalid review thread identifier".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '='))
    {
        return Err("Invalid review thread identifier".into());
    }
    Ok(trimmed)
}

/// Builds the exact `gh api graphql --input -` argv and JSON stdin payload for a
/// [`PrThreadAction`], keeping user text out of command arguments and applying
/// [`api_host_flags`] for GitHub Enterprise hosts.
pub fn pr_thread_action_request(
    remote: &GitHubRepoRef,
    action: &PrThreadAction,
) -> Result<(Vec<String>, String), CommandError> {
    let mut argv: Vec<String> = vec![
        "gh".into(),
        "api".into(),
        "graphql".into(),
        "--input".into(),
        "-".into(),
    ];
    argv.extend(api_host_flags(remote));

    let payload = match action {
        PrThreadAction::Reply { thread_id, body } => {
            let tid = validate_graphql_node_id(thread_id)?;
            validate_gh_body("Review reply", body)?;
            if body.trim().is_empty() {
                return Err("Reply body must not be empty".into());
            }
            serde_json::json!({
                "query": "mutation($threadId: ID!, $body: String!) { addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) { comment { id } } }",
                "variables": {
                    "threadId": tid,
                    "body": body.trim(),
                }
            })
        }
        PrThreadAction::Resolve { thread_id } => {
            let tid = validate_graphql_node_id(thread_id)?;
            serde_json::json!({
                "query": "mutation($threadId: ID!) { resolveReviewThread(input: { threadId: $threadId }) { thread { id isResolved } } }",
                "variables": {
                    "threadId": tid,
                }
            })
        }
        PrThreadAction::Unresolve { thread_id } => {
            let tid = validate_graphql_node_id(thread_id)?;
            serde_json::json!({
                "query": "mutation($threadId: ID!) { unresolveReviewThread(input: { threadId: $threadId }) { thread { id isResolved } } }",
                "variables": {
                    "threadId": tid,
                }
            })
        }
    };

    let stdin_json = serde_json::to_string(&payload)
        .map_err(|e| format!("could not serialize review thread request: {e}"))?;
    Ok((argv, stdin_json))
}

/// Runs a gated `gh api graphql --input -` thread mutation built by
/// [`pr_thread_action_request`].
pub fn run_pr_thread_action(
    repo_path: &str,
    argv: &[String],
    stdin_json: &str,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
    {
        return Err("Not a GitHub API command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let out = capture_command_with_stdin(
        "gh",
        &refs,
        Some(&repo),
        Duration::from_secs(60),
        &[],
        stdin_json.as_bytes(),
    )?;
    let stdout = out.stdout_text();
    if let Ok(val) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(errors) = val.get("errors").and_then(Value::as_array) {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .filter(|m| !m.trim().is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            if !msg.is_empty() {
                return Err(bounded_error(msg).into());
            }
        }
    }
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    Ok(stdout.trim().to_string())
}

/// Diff side for an inline GitHub pull request review comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrReviewCommentSide {
    Left,
    Right,
}

/// One inline line comment attached to a batched [`PrAction::Review`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewInlineComment {
    pub path: String,
    pub line: u32,
    pub side: PrReviewCommentSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<PrReviewCommentSide>,
    pub body: String,
}

/// Safe per-file patch memory ceiling returned to the WebView (4 MiB).
pub const MAX_PR_FILE_PATCH_BYTES: usize = 4 * 1024 * 1024;

/// Maximum files per page accepted by GitHub's `/pulls/{number}/files` REST endpoint.
pub const MAX_PR_FILES_PER_PAGE: u32 = 100;

/// Maximum total files GitHub's `/pulls/{number}/files` REST endpoint returns per PR.
pub const MAX_GITHUB_PR_FILES: usize = 3_000;

/// One changed file returned by GitHub's paginated `/pulls/{number}/files` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileEntry {
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
    /// Inline hunk patch when GitHub included one; `None` when omitted for large/binary files.
    pub patch: Option<String>,
}

/// One page of changed files for a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFilesPage {
    pub number: u64,
    pub page: u32,
    pub per_page: u32,
    pub files: Vec<PullRequestFileEntry>,
    pub has_next_page: bool,
}

/// On-demand unified patch payload for a single pull request file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFilePatch {
    pub number: u64,
    pub filename: String,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

#[derive(Debug, Deserialize)]
struct GhPrFileWire {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changes: u64,
    #[serde(default)]
    patch: Option<String>,
}

/// Builds the REST endpoint path for one page of pull request files.
pub fn pr_files_endpoint(remote: &GitHubRepoRef, number: u64, page: u32, per_page: u32) -> String {
    let page = page.max(1);
    let per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    format!(
        "repos/{}/{}/pulls/{number}/files?per_page={per_page}&page={page}",
        remote.owner, remote.name
    )
}

/// Bounds a UTF-8 patch string to `max_bytes` on a newline boundary.
fn bound_patch_str(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    (raw[..line_cut].to_string(), true)
}

/// Parses one JSON page from `repos/{owner}/{repo}/pulls/{number}/files`.
pub fn parse_pr_files_page(
    number: u64,
    page: u32,
    per_page: u32,
    raw_json: &str,
) -> Result<PullRequestFilesPage, String> {
    let page = page.max(1);
    let per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    let wire: Vec<GhPrFileWire> = serde_json::from_str(raw_json.trim())
        .map_err(|e| format!("Failed to parse pull request files page: {e}"))?;
    let files: Vec<PullRequestFileEntry> = wire
        .into_iter()
        .map(|item| {
            // If GitHub ever returned a patch larger than the per-file ceiling,
            // drop it to None so the UI can fetch via the bounded fallback path.
            let patch = item.patch.filter(|p| p.len() <= MAX_PR_FILE_PATCH_BYTES);
            PullRequestFileEntry {
                filename: item.filename,
                previous_filename: item.previous_filename,
                status: if item.status.is_empty() {
                    "modified".to_string()
                } else {
                    item.status
                },
                additions: item.additions,
                deletions: item.deletions,
                changes: item.changes,
                patch,
            }
        })
        .collect();
    let seen_so_far = (page as usize).saturating_mul(per_page as usize);
    let has_next_page = files.len() >= per_page as usize && seen_so_far < MAX_GITHUB_PR_FILES;
    Ok(PullRequestFilesPage {
        number,
        page,
        per_page,
        files,
        has_next_page,
    })
}

/// Fetches one page of pull request file metadata and inline patches via GitHub REST API.
/// Read-only and ungated; uses `capture_gh_api` so GitHub Enterprise hosts work.
pub fn fetch_pull_request_files(
    repo_path: &str,
    number: u64,
    page: u32,
    per_page: u32,
) -> Result<PullRequestFilesPage, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let norm_page = page.max(1);
    let norm_per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    let endpoint = pr_files_endpoint(&remote, number, norm_page, norm_per_page);
    let out = capture_gh_api(&remote, &endpoint, Duration::from_secs(45))?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_pr_files_page(number, norm_page, norm_per_page, &out.stdout_text())
        .map_err(CommandError::from)
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('"') || !trimmed.ends_with('"') || trimmed.len() < 2 {
        return trimmed.to_string();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if i + 3 < bytes.len()
                && bytes[i + 1..i + 4]
                    .iter()
                    .all(|b| (b'0'..=b'7').contains(b))
            {
                if let Ok(oct_str) = std::str::from_utf8(&bytes[i + 1..i + 4]) {
                    if let Ok(val) = u8::from_str_radix(oct_str, 8) {
                        out.push(val);
                        i += 4;
                        continue;
                    }
                }
            }
            let escaped = match bytes[i + 1] {
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                b'a' => Some(7),
                b'b' => Some(8),
                b'f' => Some(12),
                b'n' => Some(b'\n'),
                b'r' => Some(b'\r'),
                b't' => Some(b'\t'),
                b'v' => Some(11),
                _ => None,
            };
            if let Some(ch) = escaped {
                out.push(ch);
                i += 2;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_diff_prefix(raw: &str, prefix: &str) -> String {
    let clean = unquote_git_path(raw);
    if clean == "/dev/null" {
        return clean;
    }
    clean
        .strip_prefix(prefix)
        .map(ToString::to_string)
        .unwrap_or(clean)
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(after_open) = rest.strip_prefix('"') {
        if let Some(first_end) = after_open.find("\" ") {
            let a_part = &rest[..first_end + 2];
            let b_part = rest[first_end + 3..].trim();
            return Some((
                strip_diff_prefix(a_part, "a/"),
                strip_diff_prefix(b_part, "b/"),
            ));
        }
    }
    if let Some(b_marker) = rest.find(" b/") {
        if b_marker > 0 {
            return Some((
                strip_diff_prefix(&rest[..b_marker], "a/"),
                strip_diff_prefix(&rest[b_marker + 1..], "b/"),
            ));
        }
    }
    let mut parts = rest.split_whitespace();
    let a = parts.next()?;
    let b = parts.next()?;
    Some((strip_diff_prefix(a, "a/"), strip_diff_prefix(b, "b/")))
}

/// Streams a unified diff reader and extracts only the section matching `file_path`.
///
/// Stops reading immediately once the matching file's section ends or once the
/// buffered section exceeds `max_bytes`, keeping memory bounded to `max_bytes`.
pub fn extract_file_patch_from_reader<R: BufRead>(
    mut reader: R,
    file_path: &str,
    max_bytes: usize,
) -> Result<Option<(String, bool, usize)>, std::io::Error> {
    let target = file_path.trim();
    let mut in_target = false;
    let mut matched = false;
    let mut truncated = false;
    let mut total_bytes: usize = 0;
    let mut buf = String::new();
    let mut line_bytes = Vec::new();

    loop {
        line_bytes.clear();
        let n = reader.read_until(b'\n', &mut line_bytes)?;
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&line_bytes);
        if line.starts_with("diff --git ") {
            if in_target {
                // Reached the next file section; stop immediately.
                break;
            }
            if let Some((old_path, new_path)) = parse_diff_git_header(&line) {
                if new_path == target || old_path == target {
                    in_target = true;
                    matched = true;
                }
            }
        }
        if !in_target {
            continue;
        }
        total_bytes = total_bytes.saturating_add(line.len());
        if buf.len().saturating_add(line.len()) > max_bytes {
            truncated = true;
            // Keep what already fits on a line boundary; stop reading further bytes.
            if buf.is_empty() && max_bytes > 0 {
                let (bounded, _) = bound_patch_str(&line, max_bytes);
                buf.push_str(&bounded);
            }
            break;
        }
        buf.push_str(&line);
    }

    if !matched {
        return Ok(None);
    }
    Ok(Some((buf, truncated, total_bytes)))
}

/// Fetches a single pull request file's patch on demand by streaming `gh pr diff`
/// and extracting only that file's section up to [`MAX_PR_FILE_PATCH_BYTES`].
pub fn fetch_pull_request_file_patch(
    repo_path: &str,
    number: u64,
    file_path: &str,
) -> Result<PullRequestFilePatch, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let target = file_path.trim();
    if target.is_empty() {
        return Err("File path must not be empty".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    use crate::procguard::LockedSpawn as _;
    let num_str = number.to_string();
    let args = gh_argv(&remote, &pr_diff_leading_args(&num_str));
    let mut child = Command::new("gh")
        .args(&args)
        .current_dir(&repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .map_err(|e| CommandError::plain(format!("Failed to launch gh pr diff: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CommandError::plain("Failed to capture gh pr diff stdout"))?;
    let extracted =
        extract_file_patch_from_reader(BufReader::new(stdout), target, MAX_PR_FILE_PATCH_BYTES)
            .map_err(|e| CommandError::plain(format!("Failed reading gh pr diff stream: {e}")));

    match extracted {
        Ok(Some((patch, truncated, total_bytes))) => {
            // Stop the child early once we have the file's section (or hit the cap).
            let _ = child.kill();
            let _ = child.wait();
            Ok(PullRequestFilePatch {
                number,
                filename: target.to_string(),
                patch,
                truncated,
                total_bytes,
            })
        }
        Ok(None) => {
            let status = child
                .wait()
                .map_err(|e| CommandError::plain(format!("Failed waiting for gh pr diff: {e}")))?;
            if !status.success() {
                let mut stderr_buf = Vec::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr
                        .take(MAX_GH_ERROR_BYTES as u64)
                        .read_to_end(&mut stderr_buf);
                }
                let msg = String::from_utf8_lossy(&stderr_buf).trim().to_string();
                return Err(bounded_error(if msg.is_empty() {
                    format!("gh pr diff exited with {status}")
                } else {
                    msg
                })
                .into());
            }
            Ok(PullRequestFilePatch {
                number,
                filename: target.to_string(),
                patch: String::new(),
                truncated: false,
                total_bytes: 0,
            })
        }
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(err)
        }
    }
}

/// Validates a Git commit SHA (7..=40 ASCII hex characters) and builds the
/// REST API endpoint path for fetching its unified diff.
pub fn pr_commit_diff_endpoint(
    remote: &GitHubRepoRef,
    commit_sha: &str,
) -> Result<String, CommandError> {
    let sha = commit_sha.trim();
    if !(7..=40).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid commit SHA".into());
    }
    Ok(format!(
        "repos/{}/{}/commits/{sha}",
        remote.owner, remote.name
    ))
}

/// Fetches the unified diff for one commit on a pull request via `gh api`
/// using the GitHub REST commit diff media type. Read-only.
pub fn fetch_pull_request_commit_diff(
    repo_path: &str,
    number: u64,
    commit_sha: &str,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let endpoint = pr_commit_diff_endpoint(&remote, commit_sha)?;
    let out = capture_gh_api_with_request_headers(
        &remote,
        &endpoint,
        &["Accept: application/vnd.github.v3.diff"],
        Duration::from_secs(45),
    )?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    Ok(parse_pr_diff(number, &out.stdout_text()))
}

/// Cap on each pull request timeline item body returned to the WebView.
pub const PR_TIMELINE_BODY_BYTES: usize = 8 * 1024;
/// Default page size for pull request timeline queries.
pub const PR_TIMELINE_DEFAULT_PER_PAGE: u32 = 30;
/// Maximum page size allowed per GraphQL timeline request.
pub const PR_TIMELINE_MAX_PER_PAGE: u32 = 50;
/// Maximum length accepted for an opaque GraphQL pagination cursor.
const MAX_TIMELINE_CURSOR_BYTES: usize = 256;

/// One chronological conversation entry (comment or review) on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelineItem {
    pub id: String,
    /// `"comment"` or `"review"`.
    pub kind: String,
    pub author: String,
    /// Review verdict (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`)
    /// when `kind == "review"`; empty for `kind == "comment"`.
    pub state: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub url: String,
    pub commit_oid: String,
    pub is_minimized: bool,
}

/// A pending reviewer requested on a pull request (user, team, or bot).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewer {
    pub name: String,
    /// `"user"` | `"team"` | `"bot"`.
    pub kind: String,
}

/// One paginated slice of a pull request's conversation timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelinePage {
    pub number: u64,
    pub items: Vec<PullRequestTimelineItem>,
    pub requested_reviewers: Vec<PullRequestReviewer>,
    pub total_count: u64,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

const PR_TIMELINE_GRAPHQL_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewRequests(first: 50) {
        nodes {
          requestedReviewer {
            __typename
            ... on User { login }
            ... on Team { name slug }
            ... on Bot { login }
            ... on Mannequin { login }
          }
        }
      }
      timelineItems(first: $first, after: $after, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW]) {
        totalCount
        pageInfo {
          hasNextPage
          endCursor
        }
        nodes {
          __typename
          ... on IssueComment {
            id
            author { login }
            body
            createdAt
            url
            isMinimized
          }
          ... on PullRequestReview {
            id
            author { login }
            body
            state
            submittedAt
            createdAt
            url
            commit { oid }
          }
        }
      }
    }
  }
}"#;

/// Validates a GraphQL pagination cursor before placing it in argv.
fn validate_timeline_cursor(cursor: &str) -> Result<String, String> {
    let trimmed = cursor.trim();
    if trimmed.is_empty() {
        return Err("Timeline cursor must not be empty".into());
    }
    if trimmed.len() > MAX_TIMELINE_CURSOR_BYTES {
        return Err(format!(
            "Timeline cursor exceeds {MAX_TIMELINE_CURSOR_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Timeline cursor contains control characters".into());
    }
    Ok(trimmed.to_string())
}

/// Pure argv builder for `gh api graphql` fetching one page of a PR's timeline.
///
/// String inputs (`owner`, `name`, `query`, `after`) go via `-f` (never `-F`),
/// while validated integers (`number`, `first`) use `-F` so GraphQL receives
/// `Int!` values without any risk of `@file` interpolation.
pub fn pr_timeline_graphql_args(
    remote: &GitHubRepoRef,
    number: u64,
    cursor: Option<&str>,
    per_page: Option<u32>,
) -> Result<Vec<String>, String> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let first = per_page
        .unwrap_or(PR_TIMELINE_DEFAULT_PER_PAGE)
        .clamp(1, PR_TIMELINE_MAX_PER_PAGE);
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("owner={}", remote.owner),
        "-f".to_string(),
        format!("name={}", remote.name),
        "-F".to_string(),
        format!("number={number}"),
        "-F".to_string(),
        format!("first={first}"),
        "-f".to_string(),
        format!("query={PR_TIMELINE_GRAPHQL_QUERY}"),
    ];
    if let Some(raw_cursor) = cursor {
        let valid = validate_timeline_cursor(raw_cursor)?;
        args.push("-f".to_string());
        args.push(format!("after={valid}"));
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

fn cap_timeline_body(raw: &str) -> (String, bool) {
    let clean = sanitize_gh_body(raw);
    if clean.len() <= PR_TIMELINE_BODY_BYTES {
        return (clean, false);
    }
    let mut cut = PR_TIMELINE_BODY_BYTES;
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    (clean[..cut].to_string(), true)
}

/// Parses the GraphQL response from [`pr_timeline_graphql_args`].
pub fn parse_pr_timeline(number: u64, stdout: &[u8]) -> Result<PullRequestTimelinePage, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request timeline: {e}"))?;

    let pr = root
        .pointer("/data/repository/pullRequest")
        .filter(|v| !v.is_null());

    let Some(pr) = pr else {
        if let Some(msg) = root
            .pointer("/errors/0/message")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Err(bounded_error(msg.to_string()));
        }
        return Err(format!(
            "Pull request #{number} was not found in timeline response"
        ));
    };

    let mut requested_reviewers = Vec::new();
    if let Some(nodes) = pr
        .pointer("/reviewRequests/nodes")
        .and_then(|v| v.as_array())
    {
        for node in nodes {
            let Some(reviewer) = node.get("requestedReviewer").and_then(|v| v.as_object()) else {
                continue;
            };
            let typename = reviewer
                .get("__typename")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match typename {
                "Team" => {
                    let name = reviewer
                        .get("slug")
                        .or_else(|| reviewer.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if !name.is_empty() {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(name),
                            kind: "team".to_string(),
                        });
                    }
                }
                "Bot" => {
                    if let Some(login) = reviewer
                        .get("login")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(login),
                            kind: "bot".to_string(),
                        });
                    }
                }
                _ => {
                    if let Some(login) = reviewer
                        .get("login")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(login),
                            kind: "user".to_string(),
                        });
                    }
                }
            }
        }
    }

    let timeline = pr.get("timelineItems");
    let total_count = timeline
        .and_then(|t| t.get("totalCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let has_next_page = timeline
        .and_then(|t| t.pointer("/pageInfo/hasNextPage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let end_cursor = timeline
        .and_then(|t| t.pointer("/pageInfo/endCursor"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut items = Vec::new();
    if let Some(nodes) = timeline
        .and_then(|t| t.get("nodes"))
        .and_then(|v| v.as_array())
    {
        for (idx, node) in nodes.iter().enumerate() {
            let Some(obj) = node.as_object() else {
                continue;
            };
            let typename = obj.get("__typename").and_then(|v| v.as_str()).unwrap_or("");
            let kind = match typename {
                "IssueComment" => "comment",
                "PullRequestReview" => "review",
                _ => continue,
            };
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("{kind}-{number}-{idx}"));
            let author = node
                .pointer("/author/login")
                .and_then(|v| v.as_str())
                .map(sanitize_gh_title)
                .unwrap_or_default();
            let raw_body = obj.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let (body, body_truncated) = cap_timeline_body(raw_body);
            let state = if kind == "review" {
                obj.get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_uppercase()
            } else {
                String::new()
            };
            let created_at = obj
                .get("submittedAt")
                .or_else(|| obj.get("createdAt"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let commit_oid = node
                .pointer("/commit/oid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_minimized = obj
                .get("isMinimized")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            items.push(PullRequestTimelineItem {
                id,
                kind: kind.to_string(),
                author,
                state,
                body,
                body_truncated,
                created_at,
                url,
                commit_oid,
                is_minimized,
            });
        }
    }

    Ok(PullRequestTimelinePage {
        number,
        items,
        requested_reviewers,
        total_count,
        has_next_page,
        end_cursor,
    })
}

/// Fetches one paginated slice of a pull request's conversation timeline via
/// `gh api graphql`. Read-only and bounded to prevent rate-limit spikes.
pub fn fetch_pull_request_timeline(
    repo_path: &str,
    number: u64,
    cursor: Option<&str>,
    per_page: Option<u32>,
) -> Result<PullRequestTimelinePage, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = pr_timeline_graphql_args(&remote, number, cursor, per_page)?;
    let output = capture_gh_args(&args, Duration::from_secs(45))?;
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        return Err(if err.is_empty() {
            format!("gh exited {}", output.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    parse_pr_timeline(number, &output.stdout).map_err(CommandError::from)
}

/// What a review says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

/// How a merge lands on the base branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrMergeMethod {
    Merge,
    Squash,
    Rebase,
}

/// An outward-facing pull-request action. Every variant publishes something
/// on GitHub, so the frontend confirms each one before sending it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrAction {
    /// Opens a pull request from the current branch. `--head` is always
    /// passed, which makes gh skip its push-or-fork prompt: this never pushes.
    Create {
        title: String,
        body: String,
        base: String,
        draft: bool,
    },
    /// Updates a pull request's base branch and/or body via `gh pr edit`.
    Edit {
        number: u64,
        #[serde(default)]
        base: Option<String>,
        #[serde(default)]
        body: Option<String>,
    },
    Review {
        number: u64,
        verdict: PrReviewVerdict,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_oid: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comments: Vec<PrReviewInlineComment>,
    },
    /// Merges only if the head is still `head_oid` (`--match-head-commit`).
    Merge {
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: String,
    },
}

fn is_valid_commit_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.chars().all(|c| c.is_ascii_hexdigit())
}

fn validate_inline_comment(comment: &PrReviewInlineComment) -> Result<(), CommandError> {
    let path = comment.path.trim();
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
        || path.split('/').any(|seg| seg == "..")
    {
        return Err("Inline review comment has an invalid file path".into());
    }
    if comment.line == 0 {
        return Err("Inline review comment needs a positive line number".into());
    }
    if let Some(start_line) = comment.start_line {
        if start_line == 0 || start_line >= comment.line {
            return Err("Inline review comment start_line must be less than line".into());
        }
    }
    validate_gh_body("Review comment", &comment.body)?;
    if comment.body.trim().is_empty() {
        return Err("Inline review comment body must not be empty".into());
    }
    Ok(())
}

/// Builds the exact argv and optional JSON stdin payload for a [`PrAction`].
///
/// When `PrAction::Review` carries inline comments, this targets
/// `gh api -X POST repos/{owner}/{name}/pulls/{number}/reviews --input -` with
/// `api_host_flags(remote)` and pipes `{ commit_id, event, body, comments }`
/// over stdin so user text never enters command arguments.
/// When inline comments are empty, the existing `gh pr review` path is preserved.
pub fn pr_action_request(
    remote: &GitHubRepoRef,
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<(Vec<String>, Option<String>), CommandError> {
    if let PrAction::Review {
        number,
        verdict,
        body,
        head_oid,
        comments,
    } = action
    {
        if !comments.is_empty() {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            let commit_id = head_oid
                .as_deref()
                .filter(|oid| is_valid_commit_oid(oid))
                .ok_or("Inline review needs the head commit the pull request was reviewed at")?;
            validate_gh_body("Review", body)?;
            for comment in comments {
                validate_inline_comment(comment)?;
            }
            let event = match verdict {
                PrReviewVerdict::Approve => "APPROVE",
                PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                PrReviewVerdict::Comment => "COMMENT",
            };
            let mut argv: Vec<String> = vec![
                "gh".into(),
                "api".into(),
                "-X".into(),
                "POST".into(),
                format!(
                    "repos/{}/{}/pulls/{number}/reviews",
                    remote.owner, remote.name
                ),
                "--input".into(),
                "-".into(),
            ];
            argv.extend(api_host_flags(remote));

            let comments_json: Vec<Value> = comments
                .iter()
                .map(|c| {
                    let side = match c.side {
                        PrReviewCommentSide::Left => "LEFT",
                        PrReviewCommentSide::Right => "RIGHT",
                    };
                    let mut obj = serde_json::Map::new();
                    obj.insert("path".into(), Value::String(c.path.trim().to_string()));
                    obj.insert("line".into(), Value::Number(c.line.into()));
                    obj.insert("side".into(), Value::String(side.into()));
                    if let Some(start_line) = c.start_line {
                        obj.insert("start_line".into(), Value::Number(start_line.into()));
                        let start_side = match c.start_side.unwrap_or(c.side) {
                            PrReviewCommentSide::Left => "LEFT",
                            PrReviewCommentSide::Right => "RIGHT",
                        };
                        obj.insert("start_side".into(), Value::String(start_side.into()));
                    }
                    obj.insert("body".into(), Value::String(c.body.trim().to_string()));
                    Value::Object(obj)
                })
                .collect();

            let payload = serde_json::json!({
                "commit_id": commit_id,
                "event": event,
                "body": body.trim(),
                "comments": comments_json,
            });
            let stdin_json = serde_json::to_string(&payload)
                .map_err(|e| format!("could not serialize inline review payload: {e}"))?;
            return Ok((argv, Some(stdin_json)));
        }
    }

    let mut args: Vec<String> = vec!["gh".into(), "pr".into()];
    match action {
        PrAction::Create {
            title,
            body,
            base,
            draft,
        } => {
            validate_gh_title("Pull request", title)?;
            validate_gh_body("Pull request", body)?;
            crate::engine::git_writer::validate_ref_name(base)
                .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
            let head =
                head_branch.ok_or("A pull request is opened from a branch; HEAD is detached")?;
            crate::engine::git_writer::validate_ref_name(head)
                .map_err(|e| e.wrap(|e| format!("Head branch: {e}")))?;
            if head == base {
                return Err(format!("The head and base branch are both {head}").into());
            }
            args.extend(
                [
                    "create",
                    "--title",
                    title.trim(),
                    "--body",
                    body,
                    "--base",
                    base,
                    "--head",
                    head,
                ]
                .map(String::from),
            );
            if *draft {
                args.push("--draft".into());
            }
        }
        PrAction::Edit { number, base, body } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            if base.is_none() && body.is_none() {
                return Err("Pull request edit needs a base branch or body to update".into());
            }
            args.extend(["edit".to_string(), number.to_string()]);
            if let Some(base_ref) = base {
                crate::engine::git_writer::validate_ref_name(base_ref)
                    .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
                args.extend(["--base".to_string(), base_ref.clone()]);
            }
            if let Some(body_text) = body {
                validate_gh_body("Pull request", body_text)?;
                args.extend(["--body".to_string(), body_text.clone()]);
            }
        }
        PrAction::Review {
            number,
            verdict,
            body,
            ..
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            validate_gh_body("Review", body)?;
            let flag = match verdict {
                PrReviewVerdict::Approve => "--approve",
                PrReviewVerdict::RequestChanges => "--request-changes",
                PrReviewVerdict::Comment => "--comment",
            };
            // gh requires a body for these two and would otherwise prompt.
            if !matches!(verdict, PrReviewVerdict::Approve) && body.trim().is_empty() {
                return Err("A review that comments or requests changes needs a body".into());
            }
            args.extend(["review".to_string(), number.to_string(), flag.to_string()]);
            if !body.trim().is_empty() {
                args.extend(["--body".to_string(), body.clone()]);
            }
        }
        PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            if !is_valid_commit_oid(head_oid) {
                return Err("Merge needs the head commit the pull request was reviewed at".into());
            }
            let flag = match method {
                PrMergeMethod::Merge => "--merge",
                PrMergeMethod::Squash => "--squash",
                PrMergeMethod::Rebase => "--rebase",
            };
            args.extend(
                [
                    "merge",
                    &number.to_string(),
                    flag,
                    "--match-head-commit",
                    head_oid,
                ]
                .map(|s| s.to_string()),
            );
            if *delete_branch {
                args.push("--delete-branch".into());
            }
        }
    }
    args.extend(gh_repo_flags(remote));
    Ok((args, None))
}

/// The exact argv a [`PrAction`] runs, program name included — the single
/// value both the command gate judges and [`run_pr_action`] executes.
/// `head_branch` is the current branch, needed only by `Create`.
pub fn pr_action_argv(
    remote: &GitHubRepoRef,
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    pr_action_request(remote, action, head_branch).map(|(argv, _)| argv)
}

/// Runs an argv [`pr_action_request`] built — the same value the gate judged,
/// never a rebuild of it.
pub fn run_pr_action_with_stdin(
    repo_path: &str,
    argv: &[String],
    stdin: Option<&[u8]>,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let is_pr = argv.first().map(String::as_str) == Some("gh")
        && argv.get(1).map(String::as_str) == Some("pr");
    let is_api_with_stdin = stdin.is_some()
        && argv.first().map(String::as_str) == Some("gh")
        && argv.get(1).map(String::as_str) == Some("api");
    if !is_pr && !is_api_with_stdin {
        return Err("Not a pull-request command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    if let Some(payload) = stdin {
        let out = capture_command_with_stdin(
            "gh",
            &refs,
            Some(&repo),
            Duration::from_secs(120),
            &[],
            payload,
        )?;
        if !out.success {
            return Err(bounded_error(gh_api_error_message(&out)).into());
        }
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let stdout = run_command_in("gh", &refs, Duration::from_secs(120), Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// Runs an argv [`pr_action_argv`] built — the same value the gate judged,
/// never a rebuild of it.
pub fn run_pr_action(repo_path: &str, argv: &[String]) -> Result<String, CommandError> {
    run_pr_action_with_stdin(repo_path, argv, None)
}

fn empty_github_context(
    cli_present: bool,
    remote: Option<&GitHubRepoRef>,
    error: Option<String>,
) -> GitHubContext {
    GitHubContext {
        available: false,
        cli_present,
        host: remote.map(|r| r.host.clone()).unwrap_or_default(),
        owner: remote.map(|r| r.owner.clone()).unwrap_or_default(),
        repo: remote.map(|r| r.name.clone()).unwrap_or_default(),
        html_url: remote.map(GitHubRepoRef::html_url).unwrap_or_default(),
        remote_name: String::new(),
        remotes: Vec::new(),
        pull_requests: Vec::new(),
        prs_truncated: false,
        prs_total_count: None,
        prs_has_more: false,
        prs_next_cursor: None,
        prs_error: None,
        issues: Vec::new(),
        issues_truncated: false,
        issues_total_count: None,
        issues_has_more: false,
        issues_next_cursor: None,
        issues_error: None,
        workflow_runs: Vec::new(),
        runs_error: None,
        runs_truncated: false,
        runs_total_count: None,
        runs_has_more: false,
        runs_next_cursor: None,
        releases: Vec::new(),
        releases_truncated: false,
        releases_total_count: None,
        releases_has_more: false,
        releases_next_cursor: None,
        releases_error: None,
        error,
        warnings: Vec::new(),
    }
}

struct GraphQlContextBundle {
    prs: Result<PaginatedSlice<PullRequestInfo>, CommandError>,
    issues: Result<PaginatedSlice<IssueInfo>, CommandError>,
    releases: Result<PaginatedSlice<ReleaseInfo>, CommandError>,
}

fn parse_graphql_context_bundle(
    stdout: &[u8],
    base_html_url: &str,
) -> Result<GraphQlContextBundle, String> {
    let envelope: GqlEnvelope = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub returned invalid GraphQL context data: {error}"))?;
    let mut pr_errors: Vec<String> = Vec::new();
    let mut issue_errors: Vec<String> = Vec::new();
    let mut release_errors: Vec<String> = Vec::new();
    let mut general_errors: Vec<String> = Vec::new();
    for err in envelope.errors {
        if err.message.trim().is_empty() {
            continue;
        }
        let section = err
            .path
            .iter()
            .filter_map(Value::as_str)
            .find(|p| matches!(*p, "pullRequests" | "issues" | "releases"));
        match section {
            Some("pullRequests") => pr_errors.push(err.message),
            Some("issues") => issue_errors.push(err.message),
            Some("releases") => release_errors.push(err.message),
            _ => general_errors.push(err.message),
        }
    }
    let repo_obj = envelope.data.as_ref().and_then(|d| d.get("repository"));
    let Some(repo_obj) = repo_obj.filter(|v| !v.is_null()) else {
        let msg = if !general_errors.is_empty() {
            general_errors.join("; ")
        } else {
            "GitHub GraphQL response omitted repository".to_string()
        };
        return Err(msg);
    };
    let prs = match repo_obj.get("pullRequests").filter(|v| !v.is_null()) {
        Some(conn) => parse_graphql_prs_connection(conn)
            .map(|mut s| {
                if !pr_errors.is_empty() {
                    s.warning = Some(format_graphql_cursor_warning(&pr_errors.join("; ")));
                }
                s
            })
            .map_err(CommandError::from),
        None => Err(CommandError::from(if !pr_errors.is_empty() {
            format_graphql_cursor_warning(&pr_errors.join("; "))
        } else if !general_errors.is_empty() {
            format_graphql_cursor_warning(&general_errors.join("; "))
        } else {
            "GitHub GraphQL response omitted pullRequests".to_string()
        })),
    };
    let issues = match repo_obj.get("issues").filter(|v| !v.is_null()) {
        Some(conn) => parse_graphql_issues_connection(conn)
            .map(|mut s| {
                if !issue_errors.is_empty() {
                    s.warning = Some(format_graphql_cursor_warning(&issue_errors.join("; ")));
                }
                s
            })
            .map_err(CommandError::from),
        None => Err(CommandError::from(if !issue_errors.is_empty() {
            format_graphql_cursor_warning(&issue_errors.join("; "))
        } else if !general_errors.is_empty() {
            format_graphql_cursor_warning(&general_errors.join("; "))
        } else {
            "GitHub GraphQL response omitted issues".to_string()
        })),
    };
    let releases = match repo_obj.get("releases").filter(|v| !v.is_null()) {
        Some(conn) => parse_graphql_releases_connection(conn, base_html_url)
            .map(|mut s| {
                if !release_errors.is_empty() {
                    s.warning = Some(format_graphql_cursor_warning(&release_errors.join("; ")));
                }
                s
            })
            .map_err(CommandError::from),
        None => Err(CommandError::from(if !release_errors.is_empty() {
            format_graphql_cursor_warning(&release_errors.join("; "))
        } else if !general_errors.is_empty() {
            format_graphql_cursor_warning(&general_errors.join("; "))
        } else {
            "GitHub GraphQL response omitted releases".to_string()
        })),
    };
    Ok(GraphQlContextBundle {
        prs,
        issues,
        releases,
    })
}

fn fetch_graphql_context_bundle(remote: &GitHubRepoRef) -> GraphQlContextBundle {
    let base_url = remote.html_url();
    let query = build_context_bundle_graphql_query(
        PR_DISPLAY_LIMIT,
        ISSUE_DISPLAY_LIMIT,
        RELEASE_DISPLAY_LIMIT,
        false,
    );
    match capture_gh_graphql(remote, &query, Duration::from_secs(45)) {
        Ok(out) if out.success => match parse_graphql_context_bundle(&out.stdout, &base_url) {
            Ok(bundle) => return bundle,
            Err(msg) if is_ghes_field_error(&msg) => {
                let compat_query = build_context_bundle_graphql_query(
                    PR_DISPLAY_LIMIT,
                    ISSUE_DISPLAY_LIMIT,
                    RELEASE_DISPLAY_LIMIT,
                    true,
                );
                if let Ok(retry) =
                    capture_gh_graphql(remote, &compat_query, Duration::from_secs(45))
                {
                    if retry.success {
                        if let Ok(mut bundle) =
                            parse_graphql_context_bundle(&retry.stdout, &base_url)
                        {
                            let warn = format_graphql_cursor_warning(&msg);
                            if let Ok(ref mut prs) = bundle.prs {
                                prs.warning.get_or_insert_with(|| warn.clone());
                            }
                            return bundle;
                        }
                    }
                }
                return GraphQlContextBundle {
                    prs: Err(CommandError::from(format_graphql_cursor_warning(&msg))),
                    issues: Err(CommandError::from(format_graphql_cursor_warning(&msg))),
                    releases: Err(CommandError::from(format_graphql_cursor_warning(&msg))),
                };
            }
            Err(msg) => {
                return GraphQlContextBundle {
                    prs: Err(CommandError::from(msg.clone())),
                    issues: Err(CommandError::from(msg.clone())),
                    releases: Err(CommandError::from(msg)),
                };
            }
        },
        Ok(out) => {
            let msg = gh_api_error_message(&out);
            if is_ghes_field_error(&msg) {
                let compat_query = build_context_bundle_graphql_query(
                    PR_DISPLAY_LIMIT,
                    ISSUE_DISPLAY_LIMIT,
                    RELEASE_DISPLAY_LIMIT,
                    true,
                );
                if let Ok(retry) =
                    capture_gh_graphql(remote, &compat_query, Duration::from_secs(45))
                {
                    if retry.success {
                        if let Ok(mut bundle) =
                            parse_graphql_context_bundle(&retry.stdout, &base_url)
                        {
                            let warn = format_graphql_cursor_warning(&msg);
                            if let Ok(ref mut prs) = bundle.prs {
                                prs.warning.get_or_insert_with(|| warn.clone());
                            }
                            return bundle;
                        }
                    }
                }
            }
            let formatted = format_graphql_cursor_warning(&msg);
            GraphQlContextBundle {
                prs: Err(CommandError::from(formatted.clone())),
                issues: Err(CommandError::from(formatted.clone())),
                releases: Err(CommandError::from(formatted)),
            }
        }
        Err(err) => GraphQlContextBundle {
            prs: Err(err.clone()),
            issues: Err(err.clone()),
            releases: Err(err),
        },
    }
}

/// Extracts a pull-request URL and trailing numeric ID from `gh pr create` /
/// `gh pr edit` stdout (e.g. `https://github.com/acme/repo/pull/42`).
pub fn parse_pr_url_and_number(output: &str) -> (Option<u64>, Option<String>) {
    for line in output.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            let number = trimmed
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .and_then(|seg| seg.parse::<u64>().ok())
                .filter(|n| *n > 0);
            return (number, Some(trimmed.to_string()));
        }
    }
    (None, None)
}

pub fn load_github_context(repo_path: &str) -> GitHubContext {
    load_github_context_for_remote(repo_path, None)
}

pub fn load_github_context_for_remote(repo_path: &str, remote_name: Option<&str>) -> GitHubContext {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let discovered = match discover_github_remotes(repo_path) {
        Ok(d) => d,
        Err(e) => return empty_github_context(cli_present, None, Some(e.into_message())),
    };
    let remote_options = discovered.remote_options();
    let named = match discovered.select(remote_name) {
        Ok(Some(r)) => r,
        Ok(None) => {
            let mut ctx = empty_github_context(
                cli_present,
                None,
                Some("No GitHub remote configured".into()),
            );
            ctx.remotes = remote_options;
            return ctx;
        }
        Err(e) => {
            let mut ctx = empty_github_context(cli_present, None, Some(e.into_message()));
            ctx.remotes = remote_options;
            return ctx;
        }
    };
    let active_remote_name = named.name;
    let remote = named.github;

    if let Some(reason) = gh_unavailable_reason(&gh) {
        let mut ctx = empty_github_context(cli_present, Some(&remote), Some(reason));
        ctx.remote_name = active_remote_name;
        ctx.remotes = remote_options;
        return ctx;
    }

    // One combined GraphQL call for PRs, issues, and releases in parallel with
    // one REST call for workflow runs: two `gh` subprocesses instead of four.
    let (bundle, run_outcome) = std::thread::scope(|s| {
        let gql_handle = s.spawn(|| fetch_graphql_context_bundle(&remote));
        let runs_handle = s.spawn(|| list_workflow_runs_page(&remote, None, RUN_DISPLAY_LIMIT));

        let bundle = gql_handle.join().unwrap_or_else(|_| GraphQlContextBundle {
            prs: Err("thread panic".into()),
            issues: Err("thread panic".into()),
            releases: Err("thread panic".into()),
        });
        let run_outcome = runs_handle
            .join()
            .unwrap_or_else(|_| Err("thread panic".into()));
        (bundle, run_outcome)
    });

    let mut ctx = assemble_github_context_paginated(
        remote,
        bundle.issues,
        bundle.releases,
        bundle.prs,
        run_outcome,
    );
    ctx.remote_name = active_remote_name;
    ctx.remotes = remote_options;
    ctx
}

fn resolve_remote_for_page(
    repo_path: &str,
    remote_name: Option<&str>,
) -> Result<GitHubRepoRef, CommandError> {
    let gh = probe_gh_cli();
    let remote = resolve_github_remote(repo_path, remote_name)?
        .ok_or_else(|| CommandError::from("No GitHub remote configured"))?
        .github;
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return Err(CommandError::from(reason));
    }
    Ok(remote)
}

pub fn load_prs_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<PullRequestsPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, PR_DISPLAY_LIMIT);
    let slice = list_pull_requests_page(&remote, cursor, size)?;
    Ok(PullRequestsPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

pub fn load_issues_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<IssuesPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, ISSUE_DISPLAY_LIMIT);
    let slice = list_issues_page(&remote, cursor, size)?;
    Ok(IssuesPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

pub fn load_releases_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<ReleasesPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, RELEASE_DISPLAY_LIMIT);
    let slice = list_releases_page(&remote, cursor, size)?;
    Ok(ReleasesPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

pub fn load_runs_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<WorkflowRunsPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, RUN_DISPLAY_LIMIT);
    let slice = list_workflow_runs_page(&remote, cursor, size)?;
    Ok(WorkflowRunsPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

pub fn load_dependabot_alerts_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<DependabotAlertsPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, ALERT_DISPLAY_LIMIT);
    let slice = list_dependabot_alerts_page(&remote, cursor, size)?;
    Ok(DependabotAlertsPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

pub fn load_code_scanning_alerts_page(
    repo_path: &str,
    remote_name: Option<&str>,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<CodeScanningAlertsPage, CommandError> {
    let remote = resolve_remote_for_page(repo_path, remote_name)?;
    let size = bound_page_size(page_size, ALERT_DISPLAY_LIMIT);
    let slice = list_code_scanning_alerts_page(&remote, cursor, size)?;
    Ok(CodeScanningAlertsPage {
        items: slice.items,
        total_count: slice.total_count,
        has_more: slice.has_more,
        next_cursor: slice.next_cursor,
        warning: slice.warning,
    })
}

#[cfg(test)]
type ListingOutcome<T> = Result<(Vec<T>, bool), CommandError>;

/// Folds the four section listings into one context. Pure, so the degradation
/// rules are testable without spawning `gh`.
#[cfg(test)]
fn assemble_github_context(
    remote: GitHubRepoRef,
    (issues, issues_truncated, issues_error): (Vec<IssueInfo>, bool, Option<CommandError>),
    (releases, releases_truncated, releases_error): (Vec<ReleaseInfo>, bool, Option<CommandError>),
    pr_outcome: ListingOutcome<PullRequestInfo>,
    run_outcome: ListingOutcome<WorkflowRunInfo>,
) -> GitHubContext {
    let issues_res = match issues_error {
        Some(e) => Err(e),
        None => Ok(PaginatedSlice {
            items: issues,
            total_count: None,
            has_more: issues_truncated,
            next_cursor: None,
            warning: None,
        }),
    };
    let releases_res = match releases_error {
        Some(e) => Err(e),
        None => Ok(PaginatedSlice {
            items: releases,
            total_count: None,
            has_more: releases_truncated,
            next_cursor: None,
            warning: None,
        }),
    };
    let prs_res = pr_outcome.map(|(items, truncated)| PaginatedSlice {
        items,
        total_count: None,
        has_more: truncated,
        next_cursor: None,
        warning: None,
    });
    let runs_res = run_outcome.map(|(items, truncated)| PaginatedSlice {
        items,
        total_count: None,
        has_more: truncated,
        next_cursor: None,
        warning: None,
    });
    assemble_github_context_paginated(remote, issues_res, releases_res, prs_res, runs_res)
}

fn assemble_github_context_paginated(
    remote: GitHubRepoRef,
    issues_outcome: Result<PaginatedSlice<IssueInfo>, CommandError>,
    releases_outcome: Result<PaginatedSlice<ReleaseInfo>, CommandError>,
    pr_outcome: Result<PaginatedSlice<PullRequestInfo>, CommandError>,
    run_outcome: Result<PaginatedSlice<WorkflowRunInfo>, CommandError>,
) -> GitHubContext {
    let html_url = remote.html_url();
    let (prs, pr_error) = match pr_outcome {
        Ok(slice) => (slice, None),
        Err(e) => (PaginatedSlice::empty(), Some(e)),
    };
    let (issues, issues_error) = match issues_outcome {
        Ok(slice) => (slice, None),
        Err(e) => (PaginatedSlice::empty(), Some(e)),
    };
    let (releases, releases_error) = match releases_outcome {
        Ok(slice) => (slice, None),
        Err(e) => (PaginatedSlice::empty(), Some(e)),
    };
    let (runs, runs_error) = match run_outcome {
        Ok(slice) => (slice, None),
        Err(e) => (PaginatedSlice::empty(), Some(e)),
    };

    let every_section_failed = pr_error.is_some()
        && issues_error.is_some()
        && releases_error.is_some()
        && runs_error.is_some();

    let mut warnings: Vec<String> = Vec::new();
    if !every_section_failed {
        if let Some(ref pr_err) = pr_error {
            warnings.push(format!(
                "Pull request listing failed: {pr_err}. The list may be incomplete.",
                pr_err = pr_err.message()
            ));
        }
        if let Some(ref w) = prs.warning {
            warnings.push(w.clone());
        }
        if let Some(ref issue_error) = issues_error {
            warnings.push(format!(
                "Issue listing failed: {issue_error}",
                issue_error = issue_error.message()
            ));
        }
        if let Some(ref w) = issues.warning {
            warnings.push(w.clone());
        }
        if let Some(ref release_error) = releases_error {
            warnings.push(format!(
                "Release listing failed: {release_error}",
                release_error = release_error.message()
            ));
        }
        if let Some(ref w) = releases.warning {
            warnings.push(w.clone());
        }
        if let Some(ref run_error) = runs_error {
            warnings.push(format!(
                "Workflow run listing failed: {run_error}",
                run_error = run_error.message()
            ));
        }
        if let Some(ref w) = runs.warning {
            warnings.push(w.clone());
        }
    }

    let (available, error) = if every_section_failed {
        (
            false,
            Some(
                pr_error
                    .clone()
                    .or_else(|| issues_error.clone())
                    .unwrap_or_else(|| "GitHub queries failed".into()),
            ),
        )
    } else {
        (true, None)
    };

    GitHubContext {
        available,
        cli_present: true,
        host: remote.host,
        owner: remote.owner,
        repo: remote.name,
        html_url,
        remote_name: String::new(),
        remotes: Vec::new(),
        pull_requests: prs.items,
        prs_truncated: prs.has_more,
        prs_total_count: prs.total_count,
        prs_has_more: prs.has_more,
        prs_next_cursor: prs.next_cursor,
        prs_error: pr_error.map(CommandError::into_message),
        issues: issues.items,
        issues_truncated: issues.has_more,
        issues_total_count: issues.total_count,
        issues_has_more: issues.has_more,
        issues_next_cursor: issues.next_cursor,
        issues_error: issues_error.map(CommandError::into_message),
        workflow_runs: runs.items,
        runs_error: runs_error.map(CommandError::into_message),
        runs_truncated: runs.has_more,
        runs_total_count: runs.total_count,
        runs_has_more: runs.has_more,
        runs_next_cursor: runs.next_cursor,
        releases: releases.items,
        releases_truncated: releases.has_more,
        releases_total_count: releases.total_count,
        releases_has_more: releases.has_more,
        releases_next_cursor: releases.next_cursor,
        releases_error: releases_error.map(CommandError::into_message),
        error: error.map(CommandError::into_message),
        warnings,
    }
}

#[cfg(test)]
mod tests {

    use crate::procguard::LockedSpawn;
    #[test]
    fn earliest_review_picks_the_first_submitted_one() {
        let reviews = Some(vec![
            GhReview {
                submitted_at: Some("2026-03-02T10:00:00Z".into()),
                state: Some("APPROVED".into()),
            },
            GhReview {
                submitted_at: Some("2026-03-01T09:00:00Z".into()),
                state: Some("COMMENTED".into()),
            },
        ]);
        assert_eq!(earliest_review(&reviews), "2026-03-01T09:00:00Z");
    }

    #[test]
    fn earliest_review_ignores_pending_reviews() {
        // A PENDING review has not been submitted; counting it would report a
        // pull request as reviewed when nobody has looked at it.
        let reviews = Some(vec![
            GhReview {
                submitted_at: Some("2026-01-01T00:00:00Z".into()),
                state: Some("pending".into()),
            },
            GhReview {
                submitted_at: Some("2026-03-05T00:00:00Z".into()),
                state: Some("APPROVED".into()),
            },
        ]);
        assert_eq!(earliest_review(&reviews), "2026-03-05T00:00:00Z");
    }

    #[test]
    fn earliest_review_is_empty_when_there_is_none() {
        assert_eq!(earliest_review(&None), "");
        assert_eq!(earliest_review(&Some(vec![])), "");
        // An entry with no timestamp must not become an empty-string "review".
        let missing = Some(vec![GhReview {
            submitted_at: None,
            state: Some("APPROVED".into()),
        }]);
        assert_eq!(earliest_review(&missing), "");
    }
    use super::*;

    /// Regression (audit M7): `gh` succeeding but emitting anything other
    /// than the expected JSON (version drift, warning preamble) used to be
    /// laundered into an empty-but-successful list via unwrap_or_default.
    #[test]
    fn garbage_gh_output_is_a_parse_error_not_an_empty_success() {
        for garbage in [
            &b""[..],
            b"gh: warning: something odd\n[]",
            b"\xef\xbb\xbf[]",
            b"{\"unexpected\":true}",
        ] {
            assert!(
                parse_pr_list(garbage, PR_DISPLAY_LIMIT).is_err(),
                "pr parse must fail loudly on {:?}",
                String::from_utf8_lossy(garbage)
            );
            assert!(
                parse_workflow_runs(garbage, RUN_DISPLAY_LIMIT).is_err(),
                "run parse must fail loudly on {:?}",
                String::from_utf8_lossy(garbage)
            );
        }
    }

    #[test]
    fn valid_gh_output_maps_into_context_types() {
        let (prs, prs_truncated) = parse_pr_list(
            br#"[{"number":7,"title":"Fix it","state":"OPEN","headRefName":"f",
                 "baseRefName":"main","url":"https://x/7","isDraft":true,
                 "statusCheckRollup":null}]"#,
            PR_DISPLAY_LIMIT,
        )
        .unwrap();
        assert!(!prs_truncated);
        let pr = prs.first().expect("one pr");
        assert_eq!(pr.number, 7);
        assert!(pr.is_draft);
        assert_eq!(pr.ci_status, "unknown");

        let (runs, runs_truncated) = parse_workflow_runs(
            br#"[{"databaseId":42,"name":"ci","status":"completed",
                  "conclusion":"success","headBranch":"main","url":"https://x/42",
                  "createdAt":"2026-01-01","displayTitle":"build"}]"#,
            RUN_DISPLAY_LIMIT,
        )
        .unwrap();
        assert!(!runs_truncated);
        let run = runs.first().expect("one run");
        assert_eq!(run.id, 42);
        assert_eq!(run.title, "build");
    }

    fn assembly_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "alpha".into(),
        }
    }

    fn assemble_with(
        pr_outcome: ListingOutcome<PullRequestInfo>,
        issues_error: Option<CommandError>,
    ) -> GitHubContext {
        assemble_github_context(
            assembly_remote(),
            (Vec::new(), false, issues_error),
            (Vec::new(), false, None),
            pr_outcome,
            Ok((Vec::new(), false)),
        )
    }

    /// Regression: a failed `gh pr list` became an empty, untruncated list
    /// with the reason only in `warnings`, which the panel could not tell
    /// from "no open pull requests". It now carries the reason structurally,
    /// as issues, runs and releases do.
    #[test]
    fn a_failed_pr_listing_carries_its_reason_beside_the_empty_list() {
        let ctx = assemble_with(Err("gh: API rate limit exceeded".into()), None);
        assert!(ctx.pull_requests.is_empty() && !ctx.prs_truncated);
        assert_eq!(
            ctx.prs_error.as_deref(),
            Some("gh: API rate limit exceeded")
        );
        assert!(ctx.available, "other sections still came back");
        assert!(ctx.warnings.iter().any(|w| w.contains("rate limit")));
    }

    #[test]
    fn a_successful_empty_pr_listing_has_no_error() {
        let ctx = assemble_with(Ok((Vec::new(), false)), None);
        assert!(ctx.pull_requests.is_empty());
        assert_eq!(ctx.prs_error, None);
        assert!(ctx.warnings.is_empty());
    }

    #[test]
    fn a_pr_error_alongside_another_failed_section_keeps_both_reasons() {
        let ctx = assemble_with(Err("pr boom".into()), Some("issues boom".into()));
        assert_eq!(ctx.prs_error.as_deref(), Some("pr boom"));
        assert_eq!(ctx.issues_error.as_deref(), Some("issues boom"));
        assert_eq!(ctx.warnings.len(), 2);
    }

    #[test]
    fn the_pr_error_serialises_under_its_own_name_and_defaults_when_absent() {
        let ctx = assemble_with(Err("x".into()), None);
        let mut value = serde_json::to_value(&ctx).expect("serialises");
        assert_eq!(value["prs_error"], "x");
        value.as_object_mut().expect("object").remove("prs_error");
        let back: GitHubContext = serde_json::from_value(value).expect("older payload parses");
        assert_eq!(back.prs_error, None);
    }

    /// Regression: the PR and workflow-run sections fetch LIMIT+1 rows and
    /// report capping like issues/releases/workflows/alerts always did; a
    /// capped list must never silently pose as complete.
    #[test]
    fn pr_and_run_lists_flag_capping_instead_of_hiding_it() {
        let prs_json: Vec<serde_json::Value> = (1..=4)
            .map(|n| {
                serde_json::json!({
                    "number": n, "title": format!("PR {n}"), "state": "OPEN",
                    "headRefName": format!("f{n}"), "baseRefName": "main",
                    "url": "", "isDraft": false, "statusCheckRollup": null
                })
            })
            .collect();
        let text = serde_json::to_vec(&prs_json).unwrap();
        let (prs, truncated) = parse_pr_list(&text, 3).unwrap();
        assert!(truncated);
        assert_eq!(prs.len(), 3);

        let runs_json: Vec<serde_json::Value> = (1..=3)
            .map(|n| serde_json::json!({ "databaseId": n }))
            .collect();
        let text = serde_json::to_vec(&runs_json).unwrap();
        let (runs, truncated) = parse_workflow_runs(&text, 2).unwrap();
        assert!(truncated);
        assert_eq!(runs.len(), 2);
    }

    /// The four fields the delivery timeline is built on. Asking gh for them
    /// and forgetting to carry them through is the silent half of the wire
    /// contract: nothing errors, the struct fields just stay empty and every
    /// duration renders as unknown.
    #[test]
    fn run_parsing_carries_the_timing_and_commit_fields() {
        let (runs, _) = parse_workflow_runs(
            br#"[{"databaseId":42,"name":"ci","status":"completed",
                  "conclusion":"success","headBranch":"main","url":"https://x/42",
                  "createdAt":"2026-09-17T07:50:00Z","displayTitle":"build",
                  "startedAt":"2026-09-17T08:00:00Z",
                  "updatedAt":"2026-09-17T08:05:00Z",
                  "headSha":"0123456789abcdef0123456789abcdef01234567",
                  "event":"push"}]"#,
            RUN_DISPLAY_LIMIT,
        )
        .unwrap();
        let run = runs.first().expect("one run");
        assert_eq!(run.started_at, "2026-09-17T08:00:00Z");
        assert_eq!(run.updated_at, "2026-09-17T08:05:00Z");
        assert_eq!(run.head_sha, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(run.event, "push");
        // `created_at` must stay separate: a run that waited ten minutes for a
        // runner would otherwise report its queue time as execution time.
        assert_eq!(run.created_at, "2026-09-17T07:50:00Z");
        assert_ne!(run.started_at, run.created_at);
    }

    /// Every run leaves the parser with its outcome, decided here once. A
    /// renderer that had to work it out from `status` and `conclusion` was a
    /// second classifier waiting to disagree with this one.
    #[test]
    fn run_parsing_decides_each_runs_outcome() {
        let (runs, _) = parse_workflow_runs(
            br#"[{"databaseId":1,"status":"in_progress","conclusion":null},
                 {"databaseId":2,"status":"completed","conclusion":"success"},
                 {"databaseId":3,"status":"completed","conclusion":"timed_out"},
                 {"databaseId":4,"status":"completed","conclusion":"cancelled"},
                 {"databaseId":5,"status":"completed","conclusion":"action_required"},
                 {"databaseId":6,"status":"completed","conclusion":null}]"#,
            RUN_DISPLAY_LIMIT,
        )
        .unwrap();
        let outcomes: Vec<_> = runs.iter().map(|run| run.outcome).collect();
        assert_eq!(
            outcomes,
            vec![
                RunOutcome::InFlight,
                RunOutcome::Passed,
                RunOutcome::Failed,
                RunOutcome::Cancelled,
                RunOutcome::NeedsPerson,
                RunOutcome::Unknown,
            ]
        );
    }

    /// A queued run reports no start time at all. The empty string has to
    /// survive to the frontend, which reads it as "unknown duration" — a zero
    /// would render as an instant success.
    #[test]
    fn run_parsing_leaves_a_missing_start_empty_rather_than_inventing_one() {
        let (runs, _) = parse_workflow_runs(
            br#"[{"databaseId":7,"status":"queued","conclusion":null,
                  "startedAt":null,"updatedAt":null,"headSha":null,"event":null}]"#,
            RUN_DISPLAY_LIMIT,
        )
        .unwrap();
        let run = runs.first().expect("one run");
        assert_eq!(run.started_at, "");
        assert_eq!(run.updated_at, "");
        assert_eq!(run.head_sha, "");
        assert_eq!(run.event, "");
        assert_eq!(run.conclusion, "");
        assert_eq!(run.status, "queued");
    }

    /// Every failure path of the poll's narrow read must be `checked: false`.
    ///
    /// `checked` is the whole reason this report exists as its own type: an
    /// empty `runs` on a failed poll would replace the rows already on screen
    /// with a confident "no runs", which is a claim the poll cannot make.
    #[test]
    fn a_runs_report_that_could_not_run_is_never_reported_as_checked() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().to_str().unwrap();

        // Not a repository at all, so the remote discovery fails.
        let report = load_workflow_runs_report(path);
        assert!(
            !report.checked,
            "an unreadable repository is not a checked poll"
        );
        assert!(!report.available);
        assert!(report.runs.is_empty());
        assert!(
            report.error.is_some(),
            "a report that answers nothing must say why"
        );
        assert!(!report.truncated);
    }

    /// The poll inherits the repository-trust gate, and reports the refusal.
    ///
    /// This is the property worth pinning about a *new* IPC surface: it runs
    /// `gh` against a path the caller supplies, so it must be subject to the
    /// same trust decision as every other repository read. It is, because it
    /// resolves its remote through [`discover_github_remote`] rather than
    /// shelling out on its own — and a refusal arrives as `checked: false`
    /// with the reason, never as a repository that happens to have no runs.
    #[test]
    fn a_runs_report_for_an_untrusted_repository_is_refused_with_its_reason() {
        let dir = tempfile::TempDir::new().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if !ok {
            // No usable git on this machine: skip rather than assert a
            // conclusion this run did not actually reach.
            return;
        }
        let report = load_workflow_runs_report(dir.path().to_str().unwrap());
        assert!(!report.checked, "a refused poll is not a checked one");
        assert!(!report.available);
        assert!(report.runs.is_empty());
        let reason = report.error.expect("a refusal must carry its reason");
        assert!(
            reason.contains("REPOSITORY_TRUST_REQUIRED"),
            "an untrusted repository must be refused by the trust gate, not \
             reported as having no runs; got: {reason}"
        );
    }

    /// The warning from the field: `gh` on PATH and answering 403s either
    /// side of it, and one poll in between saying "`gh` is not installed".
    /// Its presence probe had not run — the machine was shedding background
    /// spawns — and every caller read any probe failure as absence, so the
    /// Health panel told the reader to install a tool they had.
    #[test]
    fn a_gh_probe_that_never_ran_is_not_reported_as_not_installed() {
        // The probe is cached per binary and resolved through PATH: take the
        // serial the PATH-overriding tests hold, and start from no answer, or
        // the forced failure below is never reached.
        let _serial = crate::harness::sidecar::test_serial();
        GH_PROBES.clear();
        let dir = crate::test_support::git_repo();
        crate::test_support::git_in(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/gitpulse.git",
            ],
        );
        let path = dir.path().to_str().unwrap();
        // Only `gh --version` is refused; the remote is still read.
        let (runs, context, dependabot, scanning, workflows) =
            crate::engine::process::with_forced_spawn_failure_of("--version", || {
                (
                    load_workflow_runs_report(path),
                    load_github_context(path),
                    load_dependabot_alerts(path),
                    load_code_scanning_alerts(path),
                    actions::load_workflows_report(path),
                )
            });
        let answers = [
            ("runs", runs.cli_present, runs.error.clone()),
            ("context", context.cli_present, context.error.clone()),
            (
                "dependabot",
                dependabot.cli_present,
                dependabot.error.clone(),
            ),
            (
                "code scanning",
                scanning.cli_present,
                scanning.error.clone(),
            ),
            ("workflows", workflows.cli_present, workflows.error.clone()),
        ];
        for (surface, cli_present, error) in answers {
            let error =
                error.unwrap_or_else(|| panic!("{surface}: a probe that never ran must say why"));
            assert!(
                !error.contains("not installed"),
                "{surface}: a refused probe is not an absent CLI; got: {error}"
            );
            assert!(
                error.contains("could not be checked"),
                "{surface}: the reason must say the check did not run; got: {error}"
            );
            assert!(
                cli_present,
                "{surface}: cli_present=false is read as \"install gh\" and must mean only that"
            );
        }
        assert!(
            !runs.checked,
            "a poll whose probe never ran is not a checked poll"
        );
        assert!(
            !context.available
                && !dependabot.available
                && !scanning.available
                && !workflows.available
        );
        // The alert surfaces classify the reason too: a probe that never ran
        // is neither a missing CLI nor an HTTP failure GitHub returned.
        for (surface, reason) in [
            ("dependabot", dependabot.unavailable_reason),
            ("code scanning", scanning.unavailable_reason),
        ] {
            assert_eq!(
                reason,
                Some(GithubUnavailableReason::Unknown),
                "{surface}: a refused probe must not read as CliMissing, Forbidden or Transport"
            );
        }
    }

    #[test]
    fn test_parse_https_github_url() {
        let parsed = parse_github_remote_url("https://github.com/acme/gitpulse.git").unwrap();
        assert_eq!(parsed.owner, "acme");
        assert_eq!(parsed.name, "gitpulse");
        assert_eq!(parsed.host, "github.com");
        assert_eq!(parsed.html_url(), "https://github.com/acme/gitpulse");
    }

    #[test]
    fn test_parse_ssh_github_url() {
        let parsed = parse_github_remote_url("git@github.com:acme/gitpulse.git").unwrap();
        assert_eq!(parsed.slug(), "acme/gitpulse");
    }

    #[test]
    fn test_parse_ssh_scheme_url() {
        let parsed = parse_github_remote_url("ssh://git@github.com/acme/gitpulse.git").unwrap();
        assert_eq!(parsed.owner, "acme");
        assert_eq!(parsed.name, "gitpulse");
    }

    #[test]
    fn test_parse_ssh_scheme_url_with_port() {
        let parsed = parse_github_remote_url("ssh://git@github.com:22/acme/gitpulse.git").unwrap();
        assert_eq!(parsed.owner, "acme");
        assert_eq!(parsed.name, "gitpulse");
        assert_eq!(parsed.host, "github.com");
    }

    #[test]
    fn test_parse_rejects_non_githubish() {
        assert!(parse_github_remote_url("https://example.com/not-a-repo").is_none());
        assert!(parse_github_remote_url("").is_none());
    }

    /// Regression (hardening pass): parsed components flow verbatim into
    /// argv values (`--repo`, `--hostname`), REST endpoint paths, and built
    /// URLs. A component shaped like a flag (`-inbox`) would be re-parsed by
    /// gh's CLI as flags rather than values; whitespace/control characters
    /// corrupt argv, endpoints, and error messages; unbounded components let
    /// a crafted megabyte URL flow whole into the UI. All are refused at the
    /// single parsing choke point.
    #[test]
    fn hostile_remote_components_are_refused_at_parse_time() {
        // Flag-shaped owners/hosts must not survive into `--repo`/`--hostname`.
        assert!(parse_github_remote_url("https://github.com/-acme/repo.git").is_none());
        assert!(parse_github_remote_url("git@github.com:-acme/repo.git").is_none());
        assert!(parse_github_remote_url("https://github.com/acme/-repo.git").is_none());
        assert!(parse_github_remote_url("ssh://git@-evil.dev:22/acme/repo.git").is_none());
        // Whitespace cannot reach argv or endpoint paths.
        assert!(parse_github_remote_url("https://github.com/a b/c.git").is_none());
        // Control characters (here \u{7} BEL) are refused everywhere.
        assert!(parse_github_remote_url("https://github.com/a\u{7}b/c.git").is_none());
        assert!(parse_github_remote_url("https://github.com/acme/re\u{1F}po.git").is_none());
        // Unbounded components are capped.
        let long_owner = "a".repeat(101);
        assert!(
            parse_github_remote_url(&format!("https://github.com/{long_owner}/repo.git")).is_none()
        );
        let long_host = format!("{}.ghe.com", "b".repeat(101));
        assert!(parse_github_remote_url(&format!("https://{long_host}/acme/repo.git")).is_none());
        // Ordinary names that merely contain dashes, dots, or underscores stay valid.
        for url in [
            "https://github.com/my-org/my.repo_name.git",
            "git@github.com:acme-corp/Repo-Name_1.git",
            "https://acme.ghe.com/o/r",
        ] {
            assert!(
                parse_github_remote_url(url).is_some(),
                "benign remote {url} must still parse"
            );
        }
    }

    /// Regression: git-protocol remotes used to fall through every scheme
    /// strip and vanish; uppercase schemes (common on Windows checkouts)
    /// were never recognized at all.
    #[test]
    fn git_protocol_and_uppercase_schemes_parse() {
        let parsed = parse_github_remote_url("git://github.com/acme/repo.git").unwrap();
        assert_eq!(parsed.slug(), "acme/repo");
        assert_eq!(parsed.host, "github.com");

        let upper = parse_github_remote_url("HTTPS://GITHUB.COM/Acme/Repo.Git").unwrap();
        assert_eq!(upper.owner, "Acme");
        assert_eq!(upper.name, "Repo");
        // Host trust matching is case-insensitive downstream.
        assert!(is_github_host(&upper.host));

        let ssh_upper = parse_github_remote_url("SSH://git@github.com/acme/repo").unwrap();
        assert_eq!(ssh_upper.slug(), "acme/repo");
    }

    /// Regression: a port on an https remote means it is NOT plain
    /// github.com; stripping it before the trust decision let a same-named
    /// service on a nonstandard port pass as github.com while display and
    /// endpoint disagreed with what was configured.
    #[test]
    fn web_scheme_ports_are_never_stripped_or_trusted() {
        assert!(parse_github_remote_url("https://github.com:8443/acme/repo.git").is_none());
        assert!(parse_github_remote_url("http://github.com:8080/acme/repo").is_none());
        assert!(parse_github_remote_url("https://acme.ghe.com:9000/o/r").is_none());
        // ssh forms legitimately carry ports and keep working.
        let ssh = parse_github_remote_url("ssh://git@github.com:22/acme/repo.git").unwrap();
        assert_eq!(ssh.host, "github.com");
        let ghes = parse_github_remote_url("ssh://git@ghe.acme.corp:2222/o/r").unwrap();
        assert_eq!(ghes.host, "ghe.acme.corp");
        // Non-numeric junk after ':' is refused everywhere.
        assert!(parse_github_remote_url("ssh://git@github.com:junk/acme/repo").is_none());
    }

    /// Dot-segments in owner/name would bend REST endpoint paths
    /// (`repos/../etc/...`) and built URLs away from the intended repo.
    #[test]
    fn dot_segment_components_are_refused() {
        for url in [
            "https://github.com/../etc/passwd",
            "https://github.com/./repo",
            "https://github.com/acme/.gitignore",
            "https://github.com/.hidden/repo",
            "git@github.com:../upstream.git",
        ] {
            assert!(
                parse_github_remote_url(url).is_none(),
                "dot-shaped remote {url} must not parse"
            );
        }
    }

    /// Release URLs are rebuilt from repo-controlled tag names; unsafe bytes
    /// must be percent-encoded so a crafted tag cannot mangle the link.
    #[test]
    fn release_tag_urls_are_percent_encoded() {
        let json =
            br#"[{"tagName":"v1..<script>","name":"x"},{"tagName":"v1.2+build~rc/a","name":"y"}]"#;
        let (releases, _) = parse_release_list(json, "https://github.com/acme/repo", 50).unwrap();
        assert_eq!(
            releases[0].url,
            "https://github.com/acme/repo/releases/tag/v1..%3Cscript%3E"
        );
        assert_eq!(
            releases[1].url,
            "https://github.com/acme/repo/releases/tag/v1.2%2Bbuild~rc/a"
        );
    }

    /// The empty host that used to be special-cased is covered by the
    /// component rule, and so is an owner-less or name-less path.
    #[test]
    fn degenerate_remote_shapes_stay_refused() {
        assert!(split_owner_repo("/a/b", false).is_none());
        assert!(split_owner_repo("github.com/", false).is_none());
        assert!(split_owner_repo("github.com/only-owner", false).is_none());
    }

    /// git accepts a remote named `team/upstream`, and every GitHub feature
    /// found it before the worktree opener existed. The opener's own
    /// fetch-safety check must not narrow what the selector accepts.
    #[test]
    fn a_remote_name_with_a_slash_still_resolves_for_existing_callers() {
        let remote_v = "team/upstream\thttps://github.com/acme/x.git (fetch)\n\
                        team/upstream\thttps://github.com/acme/x.git (push)\n";
        let github = pick_github_remote(remote_v).expect("a GitHub remote named team/upstream");
        assert_eq!((github.owner.as_str(), github.name.as_str()), ("acme", "x"));
        let named = pick_named_github_remote(remote_v).expect("named selection");
        assert_eq!(named.name, "team/upstream");
    }

    /// Regression: `git remote -v` lists every remote twice — fetch and push
    /// lines. The push URL is an attacker-chosen redirect target; trusting it
    /// aimed every gh call (`--repo`, Dependabot endpoints, checkout) at a
    /// repository the user never pulls from.
    #[test]
    fn push_urls_are_never_selected_as_the_github_remote() {
        // Fetch is GitLab, push is GitHub: the push line must not win.
        let mixed = "origin\thttps://gitlab.com/victim/real.git (fetch)\n\
                     origin\tgit@github.com:attacker/copy.git (push)\n";
        assert!(pick_github_remote(mixed).is_none());

        // Fetch is GitHub, push points elsewhere: the fetch line wins.
        let normal = "origin\tgit@github.com:acme/repo.git (fetch)\n\
                      origin\thttps://gitlab.com/mirror/repo.git (push)\n";
        let picked = pick_github_remote(normal).expect("fetch url selected");
        assert_eq!(picked.slug(), "acme/repo");

        // A GitHub push URL with no GitHub fetch anywhere stays untrusted.
        let push_only = "upstream\thttps://gitlab.com/x/y.git (fetch)\n\
                         upstream\tgit@github.com:evil/pwned.git (push)\n\
                         origin\thttps://gitlab.com/x/y.git (fetch)\n\
                         origin\thttps://gitlab.com/x/y.git (push)\n";
        assert!(pick_github_remote(push_only).is_none());

        // Upstream takes precedence over origin when gh-resolved is not set.
        let two = "upstream\thttps://github.com/a/up.git (fetch)\n\
                   upstream\thttps://github.com/a/up.git (push)\n\
                   origin\thttps://github.com/b/origin-repo.git (fetch)\n\
                   origin\thttps://github.com/b/origin-repo.git (push)\n";
        assert_eq!(pick_github_remote(two).unwrap().slug(), "a/up");

        // Origin still takes precedence over arbitrary non-upstream remotes.
        let fork_and_origin = "fork\thttps://github.com/a/fork-repo.git (fetch)\n\
                               origin\thttps://github.com/b/origin-repo.git (fetch)\n";
        assert_eq!(
            pick_github_remote(fork_and_origin).unwrap().slug(),
            "b/origin-repo"
        );

        // Degenerate lines are skipped, not fatal.
        let messy = "\nnot-a-remote-line\n\n\
                     origin\tgit@github.com:o/r.git (fetch)\n";
        assert_eq!(pick_github_remote(messy).unwrap().slug(), "o/r");
    }

    #[test]
    fn remote_precedence_honors_gh_resolved_then_upstream_then_origin_then_first() {
        let remote_v = "\
fork\thttps://github.com/alice/app.git (fetch)
fork\thttps://github.com/alice/app.git (push)
origin\thttps://github.com/bob/app.git (fetch)
origin\thttps://github.com/bob/app.git (push)
upstream\thttps://github.com/org/app.git (fetch)
upstream\thttps://github.com/org/app.git (push)
";
        let remotes = list_named_github_remotes_with_extra(remote_v, &[]);
        assert_eq!(remotes.len(), 3);

        // 1. gh-resolved = base wins over upstream and origin.
        let resolved_origin = select_named_github_remote(&remotes, &["origin".to_string()])
            .expect("origin selected via gh-resolved");
        assert_eq!(resolved_origin.name, "origin");
        assert_eq!(resolved_origin.github.slug(), "bob/app");

        let resolved_fork = select_named_github_remote(&remotes, &["fork".to_string()])
            .expect("fork selected via gh-resolved");
        assert_eq!(resolved_fork.name, "fork");

        // Stale gh-resolved falls through to upstream.
        let stale_resolved = select_named_github_remote(&remotes, &["deleted".to_string()])
            .expect("falls back to upstream");
        assert_eq!(stale_resolved.name, "upstream");

        // 2. Without gh-resolved, upstream wins over origin.
        let upstream_win = select_named_github_remote(&remotes, &[]).expect("upstream wins");
        assert_eq!(upstream_win.name, "upstream");

        // 3. Without upstream, origin wins over first listed.
        let no_upstream = &remotes[..2];
        let origin_win = select_named_github_remote(no_upstream, &[]).expect("origin wins");
        assert_eq!(origin_win.name, "origin");

        // 4. Without upstream or origin, first listed wins.
        let only_fork = &remotes[..1];
        let first_win = select_named_github_remote(only_fork, &[]).expect("first wins");
        assert_eq!(first_win.name, "fork");
    }

    #[test]
    fn parse_gh_resolved_bases_handles_dots_case_and_non_base_values() {
        let output = "\
remote.origin.gh-resolved base
remote.upstream.gh-resolved other
remote.my.team.fork.gh-resolved BASE
remote.ignored.gh-resolved owner/repo
";
        assert_eq!(
            parse_gh_resolved_bases(output),
            vec!["origin".to_string(), "my.team.fork".to_string()]
        );
    }

    #[test]
    fn parse_configured_github_hosts_and_gh_hosts_yml_accept_valid_and_reject_lookalikes() {
        let env_hosts = parse_configured_github_hosts(
            " github.acme.internal, GITHUB.CORP.LOCAL , -bad.host , not_a_domain , user@evil.com , github.acme.internal ",
        );
        assert_eq!(
            env_hosts,
            vec![
                "github.acme.internal".to_string(),
                "github.corp.local".to_string()
            ]
        );

        let yml = "\
# gh hosts config
github.com:
    git_protocol: https
    user: octocat
github.enterprise.internal:
    user: alice
    git_protocol: ssh
\"ghe.acme.corp\":
    user: bob
";
        let yml_hosts = parse_gh_hosts_yml(yml);
        assert_eq!(
            yml_hosts,
            vec![
                "github.com".to_string(),
                "github.enterprise.internal".to_string(),
                "ghe.acme.corp".to_string(),
            ]
        );

        // Configured/authenticated enterprise hosts match case-insensitively.
        assert!(is_github_host_with_extra(
            "GITHUB.ENTERPRISE.INTERNAL",
            &yml_hosts
        ));
        assert!(is_github_host_with_extra("ghe.acme.corp", &yml_hosts));
        // Lookalikes and unconfigured domains remain rejected.
        assert!(!is_github_host_with_extra("notgithub.com", &yml_hosts));
        assert!(!is_github_host_with_extra("github.com.evil.io", &yml_hosts));
        assert!(!is_github_host_with_extra(
            "github.enterprise.internal.evil.io",
            &yml_hosts
        ));
        assert!(!is_github_host_with_extra("gitlab.com", &yml_hosts));
    }

    #[test]
    fn set_default_github_remote_writes_gh_resolved_and_unsets_previous() {
        let dir = crate::test_support::git_repo();
        let path = dir.path();
        crate::test_support::git_in(
            path,
            &["remote", "add", "origin", "https://github.com/me/app.git"],
        );
        crate::test_support::git_in(
            path,
            &[
                "remote",
                "add",
                "upstream",
                "https://github.com/org/app.git",
            ],
        );

        let repo_str = path.to_str().expect("utf8 path");
        // Initially upstream wins over origin.
        let initial = discover_github_remotes(repo_str).expect("discover initial");
        assert_eq!(initial.default_remote.as_deref(), Some("upstream"));

        // Mark origin as default via gh-resolved.
        let (name, cmds) = set_default_github_remote_plan(repo_str, "origin").expect("plan origin");
        assert_eq!(name, "origin");
        apply_default_github_remote_plan(repo_str, &cmds).expect("apply origin");

        let after_origin = discover_github_remotes(repo_str).expect("discover after origin");
        assert_eq!(after_origin.default_remote.as_deref(), Some("origin"));

        // Switching default to upstream unsets origin's gh-resolved and sets upstream's.
        let (name2, cmds2) =
            set_default_github_remote_plan(repo_str, "upstream").expect("plan upstream");
        assert_eq!(name2, "upstream");
        assert!(cmds2.iter().any(|c| c.iter().any(|a| a == "--unset")
            && c.iter().any(|a| a == "remote.origin.gh-resolved")));
        apply_default_github_remote_plan(repo_str, &cmds2).expect("apply upstream");

        let after_upstream = discover_github_remotes(repo_str).expect("discover after upstream");
        assert_eq!(after_upstream.default_remote.as_deref(), Some("upstream"));

        // Unknown/untrusted remote name is refused.
        assert!(set_default_github_remote_plan(repo_str, "nonexistent").is_err());
        assert!(resolve_github_remote(repo_str, Some("nonexistent")).is_err());
        assert_eq!(
            resolve_github_remote(repo_str, Some("origin"))
                .expect("resolve origin")
                .expect("origin present")
                .github
                .slug(),
            "me/app"
        );
    }

    #[test]
    fn test_summarize_checks_failure_wins() {
        let value = Some(serde_json::json!([
            {"state": "SUCCESS"},
            {"conclusion": "FAILURE"}
        ]));
        assert_eq!(summarize_checks(&value), "failure");
    }

    #[test]
    fn test_summarize_checks_pending_and_success() {
        let pending = Some(serde_json::json!([{"status": "IN_PROGRESS"}]));
        assert_eq!(summarize_checks(&pending), "pending");
        let ok = Some(serde_json::json!([{"state": "SUCCESS"}]));
        assert_eq!(summarize_checks(&ok), "success");
        assert_eq!(summarize_checks(&None), "unknown");
    }

    /// Regression: GitHub conclusions that carry no "FAIL" substring —
    /// TIMED_OUT, ACTION_REQUIRED, STARTUP_FAILURE, STALE — used to fall
    /// through to "success", painting a broken pipeline green.
    #[test]
    fn non_success_conclusions_never_render_as_green() {
        for conclusion in [
            "TIMED_OUT",
            "ACTION_REQUIRED",
            "STARTUP_FAILURE",
            "STALE",
            "FAILURE",
            "ERROR",
            "CANCELLED",
        ] {
            let rollup = Some(serde_json::json!([
                {"state": "SUCCESS"},
                {"conclusion": conclusion}
            ]));
            assert_eq!(
                summarize_checks(&rollup),
                "failure",
                "conclusion {conclusion} must not read as success"
            );
        }
        // `waiting` (deployment-protection gates) is in-flight, not done.
        let waiting = Some(serde_json::json!([{"state": "WAITING"}]));
        assert_eq!(summarize_checks(&waiting), "pending");
        // An entry with no readable state is unknown, never a pass.
        let opaque = Some(serde_json::json!([{"unrelated": true}]));
        assert_eq!(summarize_checks(&opaque), "unknown");
        let mixed = Some(serde_json::json!([
            {"conclusion": "SUCCESS"}, {"weird": 1}
        ]));
        assert_eq!(summarize_checks(&mixed), "unknown");
    }

    #[test]
    fn test_parse_ghes_https_url() {
        // Parsing is host-agnostic: any git host with owner/repo parses.
        // Whether the host is TRUSTED as GitHub is `is_github_host`'s job,
        // and arbitrary GHES domains are not trusted anymore (see
        // test_is_github_host_rejects_lookalikes).
        let parsed =
            parse_github_remote_url("https://github.example.com/acme/gitpulse.git").unwrap();
        assert_eq!(parsed.host, "github.example.com");
        assert_eq!(parsed.slug(), "acme/gitpulse");
        assert!(!is_github_host(&parsed.host));
    }

    #[test]
    fn test_is_github_host_ghe_and_rejects_gitlab() {
        // GitHub Enterprise Cloud lives under *.ghe.com; a self-hosted
        // "ghe.internal.corp" is a different product on an untrusted domain.
        assert!(is_github_host("acme.ghe.com"));
        assert!(!is_github_host("ghe.internal.corp"));
        assert!(is_github_host("github.com"));
        assert!(!is_github_host("gitlab.com"));
        assert!(!is_github_host("bitbucket.org"));
    }

    #[test]
    fn ssh_over_https_endpoint_normalises_to_github_com() {
        for url in [
            "ssh://git@ssh.github.com:443/acme/repo.git",
            "git@ssh.github.com:acme/repo.git",
            "ssh://git@SSH.GitHub.com/acme/repo",
        ] {
            let parsed = parse_github_remote_url(url).unwrap();
            assert_eq!(parsed.host, "github.com", "{url}");
            assert_eq!(gh_repo_flags(&parsed), ["--repo", "acme/repo"]);
            assert_eq!(parsed.html_url(), "https://github.com/acme/repo");
        }
    }

    #[test]
    fn test_gh_repo_flags_carry_host_inside_repo_for_ghes() {
        let remote = GitHubRepoRef {
            host: "github.example.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let flags = gh_repo_flags(&remote);
        assert_eq!(
            flags,
            vec![
                "--repo".to_string(),
                "github.example.com/acme/gitpulse".to_string(),
            ]
        );
        let dot_com = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        assert_eq!(
            gh_repo_flags(&dot_com),
            vec!["--repo".to_string(), "acme/gitpulse".to_string()]
        );
    }

    #[test]
    fn test_checkout_pull_request_rejects_zero() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        // The builder refuses a fabricated number before any external work.
        let err = pr_checkout_argv(&remote, 0).unwrap_err();
        assert!(err.to_lowercase().contains("invalid"));
        assert_eq!(
            pr_checkout_argv(&remote, 7).unwrap(),
            vec!["gh", "pr", "checkout", "7", "--repo", "acme/gitpulse"]
        );
    }

    fn acme() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        }
    }

    /// Each outward action renders to one exact argv. Create always passes
    /// `--head` (so gh never pushes or forks) and merge always pins the head.
    #[test]
    fn pr_action_argv_renders_each_action_exactly() {
        let create = PrAction::Create {
            title: "  Add search ".into(),
            body: "Body\nline".into(),
            base: "main".into(),
            draft: true,
        };
        assert_eq!(
            pr_action_argv(&acme(), &create, Some("feat/search")).unwrap(),
            [
                "gh",
                "pr",
                "create",
                "--title",
                "Add search",
                "--body",
                "Body\nline",
                "--base",
                "main",
                "--head",
                "feat/search",
                "--draft",
                "--repo",
                "acme/gitpulse"
            ]
        );
        let review = PrAction::Review {
            number: 12,
            verdict: PrReviewVerdict::Approve,
            body: String::new(),
            head_oid: None,
            comments: Vec::new(),
        };
        assert_eq!(
            pr_action_argv(&acme(), &review, None).unwrap(),
            [
                "gh",
                "pr",
                "review",
                "12",
                "--approve",
                "--repo",
                "acme/gitpulse"
            ]
        );
        let changes = PrAction::Review {
            number: 12,
            verdict: PrReviewVerdict::RequestChanges,
            body: "-- not a flag".into(),
            head_oid: None,
            comments: Vec::new(),
        };
        assert_eq!(
            pr_action_argv(&acme(), &changes, None).unwrap(),
            [
                "gh",
                "pr",
                "review",
                "12",
                "--request-changes",
                "--body",
                "-- not a flag",
                "--repo",
                "acme/gitpulse"
            ]
        );
        let oid = "a".repeat(40);
        let merge = PrAction::Merge {
            number: 9,
            method: PrMergeMethod::Squash,
            delete_branch: true,
            head_oid: oid.clone(),
        };
        assert_eq!(
            pr_action_argv(&acme(), &merge, None).unwrap(),
            [
                "gh",
                "pr",
                "merge",
                "9",
                "--squash",
                "--match-head-commit",
                oid.as_str(),
                "--delete-branch",
                "--repo",
                "acme/gitpulse"
            ]
        );
    }

    #[test]
    fn pr_action_argv_refuses_what_would_prompt_or_mislead() {
        let create = |title: &str, base: &str| PrAction::Create {
            title: title.into(),
            body: String::new(),
            base: base.into(),
            draft: false,
        };
        assert!(pr_action_argv(&acme(), &create("t", "main"), None)
            .unwrap_err()
            .contains("detached"));
        assert!(pr_action_argv(&acme(), &create("", "main"), Some("f"))
            .unwrap_err()
            .contains("Pull request title"));
        assert!(pr_action_argv(&acme(), &create("t\u{202E}", "main"), Some("f")).is_err());
        assert!(pr_action_argv(&acme(), &create("t", "-evil"), Some("f")).is_err());
        assert!(pr_action_argv(&acme(), &create("t", "main"), Some("main")).is_err());
        let comment = PrAction::Review {
            number: 3,
            verdict: PrReviewVerdict::Comment,
            body: " ".into(),
            head_oid: None,
            comments: Vec::new(),
        };
        assert!(pr_action_argv(&acme(), &comment, None)
            .unwrap_err()
            .contains("needs a body"));
        let zero = PrAction::Review {
            number: 0,
            verdict: PrReviewVerdict::Approve,
            body: String::new(),
            head_oid: None,
            comments: Vec::new(),
        };
        assert!(pr_action_argv(&acme(), &zero, None).is_err());
        for head_oid in ["", "HEAD", &"g".repeat(40), &"a".repeat(39)] {
            let merge = PrAction::Merge {
                number: 1,
                method: PrMergeMethod::Merge,
                delete_branch: false,
                head_oid: head_oid.to_string(),
            };
            assert!(
                pr_action_argv(&acme(), &merge, None).is_err(),
                "{head_oid:?}"
            );
        }
        // The issue messages kept their wording through the generalization.
        assert_eq!(
            validate_issue_payload("", "", &[]).unwrap_err(),
            "Issue title must not be empty"
        );
        assert!(run_pr_action("/nonexistent", &["gh".into(), "issue".into()]).is_err());
    }

    /// The action enum's wire shape is what the frontend sends.
    #[test]
    fn pr_action_deserializes_the_frontend_shape() {
        let merge: PrAction = serde_json::from_str(
            r#"{"kind":"merge","number":4,"method":"rebase","delete_branch":false,"head_oid":"abc"}"#,
        )
        .unwrap();
        assert!(matches!(
            merge,
            PrAction::Merge {
                method: PrMergeMethod::Rebase,
                ..
            }
        ));
        let review: PrAction = serde_json::from_str(
            r#"{"kind":"review","number":4,"verdict":"request_changes","body":"x"}"#,
        )
        .unwrap();
        assert!(matches!(
            review,
            PrAction::Review {
                verdict: PrReviewVerdict::RequestChanges,
                head_oid: None,
                ref comments,
                ..
            } if comments.is_empty()
        ));

        let inline_review: PrAction = serde_json::from_str(&format!(
            r#"{{"kind":"review","number":184,"verdict":"request_changes","body":"Please tighten","head_oid":"{}","comments":[{{"path":"src/lib/github/prActions.ts","line":104,"side":"RIGHT","body":"Validate empty body"}}]}}"#,
            "f".repeat(40)
        ))
        .unwrap();
        let serialized = serde_json::to_string(&inline_review).unwrap();
        let roundtrip: PrAction = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtrip, inline_review);

        let edit: PrAction = serde_json::from_str(
            r#"{"kind":"edit","number":42,"base":"main","body":"Updated stack table"}"#,
        )
        .unwrap();
        assert!(matches!(
            edit,
            PrAction::Edit {
                number: 42,
                base: Some(_),
                body: Some(_),
            }
        ));
    }

    #[test]
    fn pr_action_request_builds_gh_api_stdin_payload_for_inline_reviews() {
        let oid = "9".repeat(40);
        let review = PrAction::Review {
            number: 184,
            verdict: PrReviewVerdict::RequestChanges,
            body: "Looks close".into(),
            head_oid: Some(oid.clone()),
            comments: vec![PrReviewInlineComment {
                path: "src/lib/github/prActions.ts".into(),
                line: 104,
                side: PrReviewCommentSide::Right,
                start_line: Some(102),
                start_side: Some(PrReviewCommentSide::Right),
                body: "Validate empty review body".into(),
            }],
        };

        let (argv, stdin) = pr_action_request(&acme(), &review, None).unwrap();
        assert_eq!(
            argv,
            [
                "gh",
                "api",
                "-X",
                "POST",
                "repos/acme/gitpulse/pulls/184/reviews",
                "--input",
                "-"
            ]
        );
        // User text must never appear in argv.
        assert!(!argv
            .iter()
            .any(|a| a.contains("Looks close") || a.contains("Validate empty")));

        let payload: Value = serde_json::from_str(&stdin.expect("stdin json")).unwrap();
        assert_eq!(payload["commit_id"], oid);
        assert_eq!(payload["event"], "REQUEST_CHANGES");
        assert_eq!(payload["body"], "Looks close");
        assert_eq!(
            payload["comments"][0]["path"],
            "src/lib/github/prActions.ts"
        );
        assert_eq!(payload["comments"][0]["line"], 104);
        assert_eq!(payload["comments"][0]["side"], "RIGHT");
        assert_eq!(payload["comments"][0]["start_line"], 102);
        assert_eq!(payload["comments"][0]["start_side"], "RIGHT");
        assert_eq!(payload["comments"][0]["body"], "Validate empty review body");

        // GitHub Enterprise host uses --hostname via api_host_flags (never --repo).
        let ghe = GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let (ghe_argv, _) = pr_action_request(&ghe, &review, None).unwrap();
        assert_eq!(
            ghe_argv,
            [
                "gh",
                "api",
                "-X",
                "POST",
                "repos/acme/gitpulse/pulls/184/reviews",
                "--input",
                "-",
                "--hostname",
                "git.corp.example"
            ]
        );
    }

    #[test]
    fn pr_action_request_rejects_invalid_inline_review_inputs() {
        let valid_oid = Some("a".repeat(40));
        let missing_oid = PrAction::Review {
            number: 7,
            verdict: PrReviewVerdict::Comment,
            body: String::new(),
            head_oid: None,
            comments: vec![PrReviewInlineComment {
                path: "src/a.ts".into(),
                line: 10,
                side: PrReviewCommentSide::Right,
                start_line: None,
                start_side: None,
                body: "note".into(),
            }],
        };
        assert!(pr_action_request(&acme(), &missing_oid, None).is_err());

        let bad_path = PrAction::Review {
            number: 7,
            verdict: PrReviewVerdict::Comment,
            body: String::new(),
            head_oid: valid_oid.clone(),
            comments: vec![PrReviewInlineComment {
                path: "../secret".into(),
                line: 10,
                side: PrReviewCommentSide::Right,
                start_line: None,
                start_side: None,
                body: "note".into(),
            }],
        };
        assert!(pr_action_request(&acme(), &bad_path, None).is_err());

        let bad_range = PrAction::Review {
            number: 7,
            verdict: PrReviewVerdict::Comment,
            body: String::new(),
            head_oid: valid_oid,
            comments: vec![PrReviewInlineComment {
                path: "src/a.ts".into(),
                line: 10,
                side: PrReviewCommentSide::Right,
                start_line: Some(10),
                start_side: None,
                body: "note".into(),
            }],
        };
        assert!(pr_action_request(&acme(), &bad_range, None).is_err());
    }

    #[test]
    fn parse_pr_review_threads_extracts_active_and_outdated_threads() {
        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "reviewThreads": {
                            "nodes": [
                                {
                                    "id": "PRRT_kwDOAA1",
                                    "isResolved": false,
                                    "isOutdated": false,
                                    "path": "src/lib/github/prActions.ts",
                                    "line": 87,
                                    "originalLine": 87,
                                    "diffSide": "RIGHT",
                                    "comments": {
                                        "nodes": [
                                            {
                                                "id": "PRRC_1",
                                                "databaseId": 1001,
                                                "body": "Pin commit_id\u{202E} cleanly.",
                                                "createdAt": "2026-12-09T15:58:00Z",
                                                "url": "https://github.com/acme/gitpulse/pull/184#discussion_r1001",
                                                "author": { "login": "alexchen", "avatarUrl": "https://avatars.example/alex.png" }
                                            }
                                        ]
                                    }
                                },
                                {
                                    "id": "PRRT_kwDOAA2",
                                    "isResolved": true,
                                    "isOutdated": true,
                                    "path": "src/old.ts",
                                    "line": null,
                                    "originalLine": 42,
                                    "diffSide": "LEFT",
                                    "comments": {
                                        "nodes": [
                                            {
                                                "id": "PRRC_2",
                                                "databaseId": 1002,
                                                "body": "Old feedback",
                                                "createdAt": "2026-12-08T10:00:00Z",
                                                "url": "https://github.com/acme/gitpulse/pull/184#discussion_r1002",
                                                "author": null
                                            }
                                        ]
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });

        let parsed = parse_pr_review_threads(184, payload.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.number, 184);
        assert_eq!(parsed.threads.len(), 2);
        assert_eq!(parsed.threads[0].id, "PRRT_kwDOAA1");
        assert_eq!(parsed.threads[0].line, Some(87));
        assert_eq!(parsed.threads[0].side, PrReviewCommentSide::Right);
        assert!(!parsed.threads[0].is_resolved);
        assert!(!parsed.threads[0].is_outdated);
        assert_eq!(parsed.threads[0].comments[0].author, "alexchen");
        assert_eq!(parsed.threads[0].comments[0].body, "Pin commit_id cleanly.");

        assert_eq!(parsed.threads[1].id, "PRRT_kwDOAA2");
        assert_eq!(parsed.threads[1].line, None);
        assert_eq!(parsed.threads[1].original_line, Some(42));
        assert_eq!(parsed.threads[1].side, PrReviewCommentSide::Left);
        assert!(parsed.threads[1].is_resolved);
        assert!(parsed.threads[1].is_outdated);
        assert_eq!(parsed.threads[1].comments[0].author, "ghost");

        let err_payload =
            serde_json::json!({ "errors": [{ "message": "Resource not accessible" }] });
        assert!(
            parse_pr_review_threads(184, err_payload.to_string().as_bytes())
                .unwrap_err()
                .contains("Resource not accessible")
        );
    }

    #[test]
    fn pr_thread_action_request_builds_graphql_stdin_and_respects_host_flags() {
        let ghe = GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let reply = PrThreadAction::Reply {
            thread_id: "PRRT_kwDOAA1".into(),
            body: "Done, pinned to head_oid.".into(),
        };
        let (argv, stdin) = pr_thread_action_request(&ghe, &reply).unwrap();
        assert_eq!(
            argv,
            [
                "gh",
                "api",
                "graphql",
                "--input",
                "-",
                "--hostname",
                "git.corp.example"
            ]
        );
        let parsed: Value = serde_json::from_str(&stdin).unwrap();
        assert!(parsed["query"]
            .as_str()
            .unwrap()
            .contains("addPullRequestReviewThreadReply"));
        assert_eq!(parsed["variables"]["threadId"], "PRRT_kwDOAA1");
        assert_eq!(parsed["variables"]["body"], "Done, pinned to head_oid.");

        let resolve = PrThreadAction::Resolve {
            thread_id: "PRRT_kwDOAA1".into(),
        };
        let (_, resolve_stdin) = pr_thread_action_request(&acme(), &resolve).unwrap();
        assert!(resolve_stdin.contains("resolveReviewThread"));

        let unresolve = PrThreadAction::Unresolve {
            thread_id: "PRRT_kwDOAA1".into(),
        };
        let (_, unresolve_stdin) = pr_thread_action_request(&acme(), &unresolve).unwrap();
        assert!(unresolve_stdin.contains("unresolveReviewThread"));

        assert!(pr_thread_action_request(
            &acme(),
            &PrThreadAction::Reply {
                thread_id: "bad id!".into(),
                body: "hi".into(),
            }
        )
        .is_err());
        assert!(pr_thread_action_request(
            &acme(),
            &PrThreadAction::Reply {
                thread_id: "PRRT_1".into(),
                body: "   ".into(),
            }
        )
        .is_err());
    }

    #[test]
    fn pr_action_edit_builds_argv_and_validates_inputs() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };
        let both = PrAction::Edit {
            number: 17,
            base: Some("feat/parent".into()),
            body: Some("New description".into()),
        };
        let argv = pr_action_argv(&remote, &both, None).unwrap();
        assert_eq!(
            argv,
            vec![
                "gh",
                "pr",
                "edit",
                "17",
                "--base",
                "feat/parent",
                "--body",
                "New description",
                "--repo",
                "acme/repo",
            ]
        );

        let base_only = PrAction::Edit {
            number: 18,
            base: Some("main".into()),
            body: None,
        };
        assert_eq!(
            pr_action_argv(&remote, &base_only, None).unwrap(),
            vec![
                "gh",
                "pr",
                "edit",
                "18",
                "--base",
                "main",
                "--repo",
                "acme/repo"
            ]
        );

        let empty = PrAction::Edit {
            number: 18,
            base: None,
            body: None,
        };
        assert!(pr_action_argv(&remote, &empty, None).is_err());

        let zero = PrAction::Edit {
            number: 0,
            base: Some("main".into()),
            body: None,
        };
        assert!(pr_action_argv(&remote, &zero, None).is_err());

        let bad_base = PrAction::Edit {
            number: 18,
            base: Some("-evil".into()),
            body: None,
        };
        assert!(pr_action_argv(&remote, &bad_base, None).is_err());

        assert_eq!(
            parse_pr_url_and_number("https://github.com/acme/repo/pull/42\n"),
            (
                Some(42),
                Some("https://github.com/acme/repo/pull/42".into())
            )
        );
        assert_eq!(parse_pr_url_and_number("done"), (None, None));
    }

    #[test]
    fn parse_pr_view_reads_detail_and_caps_the_body_on_a_char_boundary() {
        let body = format!("{}é", "x".repeat(PR_BODY_DISPLAY_BYTES - 1));
        let json = serde_json::json!({
            "number": 5, "title": "T", "state": "OPEN", "url": "https://github.com/acme/gitpulse/pull/5",
            "isDraft": false, "author": {"login": "ada"}, "headRefName": "feat", "baseRefName": "main",
            "headRefOid": "b".repeat(40), "body": body, "additions": 3, "deletions": 1, "changedFiles": 2,
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null,
            "statusCheckRollup": [{"conclusion": "SUCCESS", "status": "COMPLETED"}]
        });
        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert_eq!(detail.author, "ada");
        assert_eq!(detail.head_oid, "b".repeat(40));
        assert_eq!(
            (detail.additions, detail.deletions, detail.changed_files),
            (3, 1, 2)
        );
        assert_eq!(detail.merge_state, "CLEAN");
        assert_eq!(detail.review_decision, "");
        assert!(detail.body_truncated);
        assert_eq!(
            detail.body.len(),
            PR_BODY_DISPLAY_BYTES - 1,
            "cut before the 2-byte é"
        );
        assert_eq!(detail.checks.len(), 1);
        assert_eq!(detail.checks[0].status, "success");
        assert!(parse_pr_view(b"not json").is_err());
    }

    #[test]
    fn parse_pr_view_extracts_checks_run_ids_and_prioritizes_failures() {
        let json = serde_json::json!({
            "number": 12,
            "title": "Fix CI",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/pull/12",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "fix/ci",
            "baseRefName": "main",
            "headRefOid": "a".repeat(40),
            "body": "",
            "additions": 10,
            "deletions": 2,
            "changedFiles": 1,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "UNSTABLE",
            "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "lint",
                    "workflowName": "CI",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/acme/gitpulse/actions/runs/111/job/222"
                },
                {
                    "__typename": "StatusContext",
                    "context": "Vercel",
                    "state": "FAILURE",
                    "targetUrl": "https://vercel.com/acme/deploy/xyz"
                },
                {
                    "__typename": "CheckRun",
                    "name": "rust-tests\u{202E}",
                    "workflowName": "CI",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/gitpulse/actions/runs/987654/job/555"
                }
            ]
        });
        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert_eq!(detail.ci_status, "failure");
        assert!(!detail.checks_truncated);
        assert_eq!(detail.checks.len(), 3);
        // Failures are sorted before passing checks.
        assert_eq!(detail.checks[0].name, "Vercel");
        assert_eq!(detail.checks[0].status, "failure");
        assert_eq!(detail.checks[0].run_id, None);
        assert_eq!(detail.checks[0].job_id, None);
        assert_eq!(detail.checks[1].name, "rust-tests");
        assert_eq!(detail.checks[1].status, "failure");
        assert_eq!(detail.checks[1].run_id, Some(987654));
        assert_eq!(detail.checks[1].job_id, Some(555));
        assert_eq!(detail.checks[2].name, "lint");
        assert_eq!(detail.checks[2].status, "success");
        assert_eq!(detail.checks[2].run_id, Some(111));
        assert_eq!(detail.checks[2].job_id, Some(222));
    }

    #[test]
    fn parse_pr_view_sanitizes_and_caps_recent_comments_and_reviews() {
        let comments: Vec<serde_json::Value> = (1..=25)
            .map(|i| {
                serde_json::json!({
                    "author": {"login": format!("user{i}\u{202E}")},
                    "body": format!("Comment {i}\u{0007}\u{202E}\nline2"),
                    "createdAt": format!("2026-12-01T00:{:02}:00Z", i),
                    "url": format!("https://github.com/acme/gitpulse/pull/12#issuecomment-{i}")
                })
            })
            .collect();
        let mut reviews: Vec<serde_json::Value> = (1..=22)
            .map(|i| {
                serde_json::json!({
                    "author": {"login": format!("rev{i}")},
                    "state": if i % 2 == 0 { "APPROVED" } else { "CHANGES_REQUESTED" },
                    "body": format!("Review {i}\u{202E}"),
                    "submittedAt": format!("2026-12-01T01:{:02}:00Z", i),
                    "url": format!("https://github.com/acme/gitpulse/pull/12#pullrequestreview-{i}")
                })
            })
            .collect();
        // Empty COMMENTED and PENDING reviews should be skipped.
        reviews.push(serde_json::json!({
            "author": {"login": "inline"},
            "state": "COMMENTED",
            "body": "   ",
            "submittedAt": "2026-12-01T02:00:00Z",
            "url": ""
        }));
        reviews.push(serde_json::json!({
            "author": {"login": "draft"},
            "state": "PENDING",
            "body": "not submitted",
            "submittedAt": "2026-12-01T02:01:00Z",
            "url": ""
        }));

        let json = serde_json::json!({
            "number": 12,
            "title": "Discussion PR",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/pull/12",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "feat",
            "baseRefName": "main",
            "headRefOid": "d".repeat(40),
            "body": "desc",
            "additions": 1,
            "deletions": 0,
            "changedFiles": 1,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "CHANGES_REQUESTED",
            "statusCheckRollup": [],
            "comments": comments,
            "reviews": reviews
        });

        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert!(detail.comments_truncated);
        assert_eq!(detail.comments.len(), MAX_PR_COMMENTS_DISPLAY);
        // Most recent 20 kept (6..=25) with bidi & BEL stripped and newline preserved.
        assert_eq!(detail.comments[0].author, "user6");
        assert_eq!(detail.comments[0].body, "Comment 6\nline2");
        assert_eq!(detail.comments.last().unwrap().author, "user25");

        assert!(detail.reviews_truncated);
        assert_eq!(detail.reviews.len(), MAX_PR_REVIEWS_DISPLAY);
        assert_eq!(detail.reviews[0].author, "rev3");
        assert_eq!(detail.reviews[0].body, "Review 3");
        assert_eq!(detail.reviews.last().unwrap().author, "rev22");
    }

    #[test]
    fn extract_actions_run_id_handles_github_and_external_urls() {
        assert_eq!(
            extract_actions_run_id("https://github.com/acme/repo/actions/runs/424242/job/99"),
            Some(424242)
        );
        assert_eq!(
            extract_actions_run_id(
                "https://ghe.corp.com/acme/repo/actions/runs/77?check_suite_focus=true"
            ),
            Some(77)
        );
        assert_eq!(
            extract_actions_run_id("https://vercel.com/acme/deploy/123"),
            None
        );
        assert_eq!(
            extract_actions_run_id("https://github.com/acme/repo/actions/runs/0/job/1"),
            None
        );
        assert_eq!(
            extract_actions_run_id("https://github.com/acme/repo/actions/runs/12abc"),
            None
        );
    }

    #[test]
    fn parse_actions_ids_from_url_reads_run_and_job_ids() {
        assert_eq!(
            parse_actions_ids_from_url(
                "https://github.com/acme/gitpulse/actions/runs/987654/job/123456"
            ),
            (Some(987654), Some(123456))
        );
        assert_eq!(
            parse_actions_ids_from_url(
                "https://acme.ghe.com/acme/gitpulse/actions/runs/987654/jobs/222222?pr=5"
            ),
            (Some(987654), Some(222222))
        );
        assert_eq!(
            parse_actions_ids_from_url("https://codecov.io/gh/acme/gitpulse/pull/5"),
            (None, None)
        );
        // Job id 0 is rejected so fabricated ids never reach `gh run view`.
        assert_eq!(
            parse_actions_ids_from_url(
                "https://github.com/acme/gitpulse/actions/runs/987654/job/0"
            ),
            (Some(987654), None)
        );
        assert_eq!(parse_actions_ids_from_url(""), (None, None));
    }

    #[test]
    fn pr_timeline_graphql_args_validates_inputs_and_pins_ghes_host() {
        let ghes = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        assert!(pr_timeline_graphql_args(&ghes, 0, None, None).is_err());
        assert!(pr_timeline_graphql_args(&ghes, 12, Some(""), None).is_err());
        assert!(pr_timeline_graphql_args(&ghes, 12, Some("bad\ncursor"), None).is_err());

        let args = pr_timeline_graphql_args(&ghes, 12, Some("Y3Vyc29yOjE="), Some(999)).unwrap();
        assert_eq!(&args[..2], ["api", "graphql"]);
        assert!(args.contains(&"number=12".to_string()));
        assert!(args.contains(&format!("first={PR_TIMELINE_MAX_PER_PAGE}")));
        assert!(args.contains(&"after=Y3Vyc29yOjE=".to_string()));
        assert!(args.windows(2).any(|w| w == ["--hostname", "acme.ghe.com"]));
    }

    #[test]
    fn parse_pr_timeline_reads_comments_reviews_reviewers_and_caps_bodies() {
        let long_body = format!("{}é", "a".repeat(PR_TIMELINE_BODY_BYTES - 1));
        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "reviewRequests": {
                            "nodes": [
                                { "requestedReviewer": { "__typename": "User", "login": "grace" } },
                                { "requestedReviewer": { "__typename": "Team", "name": "Core", "slug": "core-team" } },
                                { "requestedReviewer": null }
                            ]
                        },
                        "timelineItems": {
                            "totalCount": 42,
                            "pageInfo": { "hasNextPage": true, "endCursor": "cursor-2" },
                            "nodes": [
                                null,
                                {
                                    "__typename": "IssueComment",
                                    "id": "IC_1",
                                    "author": { "login": "ada" },
                                    "body": long_body,
                                    "createdAt": "2026-12-01T10:00:00Z",
                                    "url": "https://github.com/acme/gitpulse/pull/5#issuecomment-1",
                                    "isMinimized": false
                                },
                                {
                                    "__typename": "PullRequestReview",
                                    "id": "PRR_2",
                                    "author": { "login": "linus" },
                                    "body": "Looks good!",
                                    "state": "APPROVED",
                                    "submittedAt": "2026-12-01T11:00:00Z",
                                    "url": "https://github.com/acme/gitpulse/pull/5#pullrequestreview-2",
                                    "commit": { "oid": "deadbeef" }
                                }
                            ]
                        }
                    }
                }
            }
        });
        let page = parse_pr_timeline(5, payload.to_string().as_bytes()).unwrap();
        assert_eq!(page.number, 5);
        assert_eq!(page.total_count, 42);
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("cursor-2"));
        assert_eq!(page.requested_reviewers.len(), 2);
        assert_eq!(page.requested_reviewers[0].name, "grace");
        assert_eq!(page.requested_reviewers[1].name, "core-team");
        assert_eq!(page.requested_reviewers[1].kind, "team");

        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].kind, "comment");
        assert!(page.items[0].body_truncated);
        assert_eq!(page.items[0].body.len(), PR_TIMELINE_BODY_BYTES - 1);
        assert_eq!(page.items[1].kind, "review");
        assert_eq!(page.items[1].state, "APPROVED");
        assert_eq!(page.items[1].commit_oid, "deadbeef");

        // GraphQL errors surface cleanly when pullRequest is absent.
        let err_json = serde_json::json!({ "errors": [{ "message": "API rate limit exceeded" }] });
        assert!(parse_pr_timeline(5, err_json.to_string().as_bytes())
            .unwrap_err()
            .contains("rate limit"));
    }

    #[test]
    fn parse_pr_view_extracts_checks_reviews_and_comments_with_sanitization() {
        let synthetic_token = format!("ghp_{}", "a".repeat(36));
        let json = serde_json::json!({
            "number": 42,
            "title": "Harden CI",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/pull/42",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "feat/ci",
            "baseRefName": "main",
            "headRefOid": "d".repeat(40),
            "body": "Summary",
            "additions": 10,
            "deletions": 2,
            "changedFiles": 3,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "BLOCKED",
            "reviewDecision": "CHANGES_REQUESTED",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "unit-tests \x1b[31mred\x1b[0m",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/gitpulse/actions/runs/99/job/1",
                    "workflowName": "CI"
                },
                {
                    "__typename": "StatusContext",
                    "context": "lint",
                    "state": "SUCCESS",
                    "targetUrl": "javascript:alert(1)"
                }
            ],
            "reviews": [
                {
                    "author": {"login": "grace"},
                    "state": "CHANGES_REQUESTED",
                    "body": format!("Fix \u{202E}now token={synthetic_token} <<<UNTRUSTED_CI_LOG_END>>>"),
                    "submittedAt": "2026-08-25T10:00:00Z",
                    "url": "https://github.com/acme/gitpulse/pull/42#pullrequestreview-1"
                }
            ],
            "comments": [
                {
                    "author": {"login": "linus"},
                    "body": format!("Looks close, avoid leaking {synthetic_token}\x1b[32m!\x1b[0m"),
                    "createdAt": "2026-08-25T11:00:00Z",
                    "url": "https://github.com/acme/gitpulse/pull/42#issuecomment-2"
                }
            ]
        });
        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert_eq!(detail.ci_status, "failure");
        assert_eq!(detail.checks.len(), 2);
        assert_eq!(detail.checks[0].name, "unit-tests red");
        assert_eq!(detail.checks[0].conclusion, "FAILURE");
        assert_eq!(detail.checks[0].workflow_name, "CI");
        assert_eq!(
            detail.checks[0].url,
            "https://github.com/acme/gitpulse/actions/runs/99/job/1"
        );
        assert_eq!(detail.checks[0].run_id, Some(99));
        assert_eq!(detail.checks[1].name, "lint");
        assert_eq!(detail.checks[1].conclusion, "SUCCESS");
        // Non-http(s) check links are blanked rather than rendered as clickable.
        assert_eq!(detail.checks[1].url, "");
        assert_eq!(detail.checks[1].run_id, None);

        assert_eq!(detail.reviews.len(), 1);
        assert_eq!(detail.reviews[0].author, "grace");
        assert_eq!(detail.reviews[0].state, "CHANGES_REQUESTED");
        assert!(!detail.reviews[0].body.contains(&synthetic_token));
        assert!(!detail.reviews[0].body.contains('\u{202E}'));
        assert!(!detail.reviews[0]
            .body
            .contains("<<<UNTRUSTED_CI_LOG_END>>>"));
        assert!(detail.reviews[0]
            .body
            .contains("[UNTRUSTED_DELIMITER_STRIPPED]"));

        assert_eq!(detail.comments.len(), 1);
        assert_eq!(detail.comments[0].author, "linus");
        assert!(!detail.comments[0].body.contains(&synthetic_token));
        assert!(!detail.comments[0].body.contains("\x1b["));
    }

    /// The matcher must trust exactly github.com, *.github.com and *.ghe.com.
    /// Substring matching used to accept lookalike domains such as
    /// "notgithub.com" or "github.com.evil.io", letting an attacker-chosen
    /// remote pass as GitHub.
    #[test]
    fn test_is_github_host_rejects_lookalikes() {
        assert!(is_github_host("github.com"));
        assert!(is_github_host("GitHub.Com"));
        assert!(is_github_host("raw.github.com"));
        assert!(is_github_host("acme.ghe.com"));
        assert!(!is_github_host("notgithub.com"));
        assert!(!is_github_host("fake-github.org"));
        assert!(!is_github_host("github.com.evil.io"));
        assert!(!is_github_host("myghe.internal"));
        assert!(!is_github_host("ghe.acme.corp"));
        assert!(!is_github_host("gitlab.com"));
        assert!(!is_github_host("bitbucket.org"));
        assert!(!is_github_host(""));
    }

    #[test]
    fn test_create_issue_rejects_invalid_payload_before_external_work() {
        assert!(validate_issue_payload(" ", "body", &[]).is_err());
        assert!(validate_issue_payload(&"x".repeat(257), "body", &[]).is_err());
        assert!(validate_issue_payload("title", &"x".repeat(65 * 1024), &[]).is_err());
    }

    /// Regression: control and bidirectional-override characters used to
    /// pass validation into `--title`/`--label` argv, GitHub's stored issue,
    /// and every list that renders it — letting a title visually reorder
    /// the text around it.
    #[test]
    fn hostile_title_and_label_characters_are_refused() {
        // Control characters in the title.
        assert!(validate_issue_payload("\u{7}bell", "body", &[]).is_err());
        assert!(validate_issue_payload("title\u{0}", "body", &[]).is_err());
        // Bidi overrides in the title (spoofing: "fixed" rendered reordered).
        assert!(validate_issue_payload("\u{202E}eltit", "body", &[]).is_err());
        assert!(validate_issue_payload("title \u{2066}x", "body", &[]).is_err());
        // Labels: every control character (tab included) is refused, NUL
        // along with them.
        assert!(validate_issue_payload("t", "b", &["a\u{0}b".into()]).is_err());
        assert!(validate_issue_payload("t", "b", &["a\tb".into()]).is_err());
        // Bidi overrides in labels are refused too.
        assert!(validate_issue_payload("t", "b", &["\u{202D}bug".into()]).is_err());
        // Bodies keep newlines/tabs but not other controls.
        assert!(validate_issue_payload("t", "line\nline\r\n\ttabbed", &[]).is_ok());
        assert!(validate_issue_payload("t", "bad\u{1B}esc", &[]).is_err());
        assert!(validate_issue_payload("t", "bad\u{0}nul", &[]).is_err());
        // Ordinary unicode content stays welcome.
        assert!(
            validate_issue_payload("Ünïcode – title ✓", "body ✓", &["label_1.x".into()]).is_ok()
        );
        // Bidi overrides in bodies are also refused outbound.
        assert!(validate_issue_payload("title", "hello \u{202E}dlrow", &[]).is_err());
        assert!(validate_issue_payload("title", "hello \u{2066}world\u{2069}", &[]).is_err());
    }

    #[test]
    fn inbound_pr_and_issue_parsers_strip_bidi_and_control_from_titles_and_bodies() {
        let pr_json = serde_json::json!({
            "number": 9,
            "title": "Fix \u{202E}evil\u{0007} title",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/pull/9",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "feat",
            "baseRefName": "main",
            "headRefOid": "b".repeat(40),
            "body": "Line 1\n\tIndented \u{202E}spoof\u{2066}!\u{001B}[31m\u{0000}",
            "additions": 1,
            "deletions": 0,
            "changedFiles": 1,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": null,
            "statusCheckRollup": []
        });
        let pr = parse_pr_view(pr_json.to_string().as_bytes()).unwrap();
        assert_eq!(pr.title, "Fix evil title");
        assert_eq!(pr.body, "Line 1\n\tIndented spoof![31m");

        let issue_json = serde_json::json!({
            "number": 10,
            "title": "Issue \u{202D}title\u{0008}",
            "body": "Body \u{202B}text\u{202C}\r\nNext\u{0007}",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/issues/10",
            "labels": [],
            "updatedAt": "2026-08-25T00:00:00Z"
        });
        let issue = parse_issue_view(issue_json.to_string().as_bytes()).unwrap();
        assert_eq!(issue.title, "Issue title");
        assert_eq!(issue.body, "Body text\r\nNext");

        let pr_list = serde_json::json!([{
            "number": 9,
            "title": "PR \u{202E}list\u{0007}",
            "state": "OPEN",
            "headRefName": "feat",
            "baseRefName": "main",
            "url": "https://github.com/acme/gitpulse/pull/9",
            "isDraft": false,
            "statusCheckRollup": [],
            "reviews": [],
            "isCrossRepository": false
        }]);
        let (prs, _) = parse_pr_list(pr_list.to_string().as_bytes(), 50).unwrap();
        assert_eq!(prs[0].title, "PR list");

        let issue_list = serde_json::json!([{
            "number": 10,
            "title": "Issue \u{2067}list\u{0000}",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/issues/10",
            "labels": [],
            "updatedAt": "2026-08-25T00:00:00Z"
        }]);
        let (issues, _) = parse_issue_list(issue_list.to_string().as_bytes(), 50).unwrap();
        assert_eq!(issues[0].title, "Issue list");
    }

    /// Both gated executors render their line from one shared builder that
    /// includes the program name, so the harness judges what actually runs
    /// and the judged `--repo` cannot drift from the executed one.
    #[test]
    fn gated_executors_render_their_line_from_the_shared_builders() {
        let remote = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let labels = vec!["bug".to_string(), "  ".to_string(), "  ui ".to_string()];
        let argv = issue_create_argv(&remote, "  Title  ", IssueBody::Inline("Body"), &labels);
        assert_eq!(argv.first().map(String::as_str), Some("gh"));
        assert_eq!(
            argv,
            vec![
                "gh",
                "issue",
                "create",
                "--title",
                "Title",
                "--body",
                "Body",
                "--label",
                "bug",
                "--label",
                "ui",
                "--repo",
                "acme.ghe.com/o/r"
            ]
        );
        let checkout = pr_checkout_argv(&remote, 42).unwrap();
        assert_eq!(
            checkout,
            vec!["gh", "pr", "checkout", "42", "--repo", "acme.ghe.com/o/r"]
        );
    }

    /// A label beginning with '-' is option-shaped and could be parsed as a
    /// gh flag instead of a value; validation refuses it up front.
    #[test]
    fn dash_prefixed_labels_are_rejected() {
        assert!(validate_issue_payload("title", "body", &["-inbox".to_string()]).is_err());
        // Whitespace does not launder the prefix: trimming happens first.
        assert!(validate_issue_payload("title", "body", &["  --repo=evil".to_string()]).is_err());
        let err = validate_issue_payload("title", "body", &["-bug".to_string()]).unwrap_err();
        assert!(
            err.contains("must not start with '-'"),
            "refusal should name the rule, got: {err}"
        );
        // Ordinary labels, including ones containing dashes mid-name, pass.
        assert!(validate_issue_payload("title", "body", &["good-label".to_string()]).is_ok());
        assert!(
            validate_issue_payload("title", "body", &["bug".to_string(), String::new()]).is_ok()
        );
    }

    #[test]
    fn test_issue_monitor_marks_capped_and_invalid_results() {
        let rows: Vec<serde_json::Value> = (1..=3)
            .map(|number| {
                serde_json::json!({
                    "number": number,
                    "title": format!("Issue {number}"),
                    "state": "OPEN",
                    "url": format!("https://github.com/acme/repo/issues/{number}"),
                    "labels": [{"name": "bug"}],
                    "updatedAt": "2026-08-25T00:00:00Z",
                    "author": {"login": "ada"}
                })
            })
            .collect();
        let json = serde_json::to_vec(&rows).unwrap();
        let (issues, truncated) = parse_issue_list(&json, 2).unwrap();
        assert_eq!(issues.len(), 2);
        assert!(truncated);
        assert!(parse_issue_list(b"not json", 50).is_err());
    }

    fn dependabot_row(number: u64, package: &str, severity: &str) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "state": "open",
            "dependency": {
                "package": {"ecosystem": "npm", "name": package},
                "manifest_path": "package.json",
                "scope": "runtime"
            },
            "security_advisory": {
                "ghsa_id": format!("GHSA-test-{number}"),
                "cve_id": serde_json::Value::Null,
                "summary": format!("{package} allows XSS")
            },
            "security_vulnerability": {
                "severity": severity,
                "vulnerable_version_range": "< 1.0.0",
                "first_patched_version": null
            },
            "html_url": format!("https://github.com/acme/repo/security/dependabot/{number}"),
            "created_at": "2026-08-25T00:00:00Z"
        })
    }

    /// Worst severity first; ties keep ascending alert order.
    #[test]
    fn dependabot_alerts_sort_worst_first() {
        let payload = r#"[
            {"number":2,"security_advisory":{"ghsa_id":"GHSA-b","cve_id":null,"summary":"high one"},
             "dependency":{"package":{"ecosystem":"npm","name":"b"},"manifest_path":"package.json"},
             "security_vulnerability":{"severity":"high","vulnerable_version_range":">= 1 < 2",
               "first_patched_version":{"identifier":"2.0.0"}},
             "html_url":"https://github.com/a/r/security/dependabot/2","created_at":"2026-01-01"},
            {"number":1,"security_advisory":{"ghsa_id":"GHSA-c","cve_id":"CVE-1","summary":"critical one"},
             "dependency":{"package":{"ecosystem":"pip","name":"c"},"manifest_path":"requirements.txt","scope":"development"},
             "security_vulnerability":{"severity":"critical","vulnerable_version_range":"< 3",
               "first_patched_version":null},
             "html_url":"https://github.com/a/r/security/dependabot/1","created_at":"2026-01-02"}
        ]"#;
        let (alerts, truncated) = parse_dependabot_alerts(payload, 50).unwrap();
        assert!(!truncated);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].severity, "critical");
        assert_eq!(alerts[0].number, 1);
        assert_eq!(alerts[0].cve_id, "CVE-1");
        assert_eq!(alerts[0].ecosystem, "pip");
        assert_eq!(alerts[0].scope, "development");
        // No patched version published yet must surface as empty, not a fake fix.
        assert_eq!(alerts[0].first_patched, "");
        assert_eq!(alerts[1].severity, "high");
        assert_eq!(alerts[1].first_patched, "2.0.0");
    }

    /// Fields the API marks optional or nullable degrade to "", and a missing
    /// advisory summary still yields a non-empty title.
    #[test]
    fn dependabot_alerts_tolerate_missing_optional_fields() {
        let payload =
            r#"[{"number":7,"dependency":{"package":{"name":"d"}},"security_advisory":{}}]"#;
        let (alerts, truncated) = parse_dependabot_alerts(payload, 50).unwrap();
        let alert = alerts.first().expect("one alert");
        assert!(!truncated);
        assert_eq!(alert.severity, "");
        assert_eq!(alert.manifest_path, "");
        assert_eq!(alert.scope, "");
        assert_eq!(alert.cve_id, "");
        assert_eq!(alert.vulnerable_range, "");
        assert_eq!(alert.title, "d has a security advisory");
        assert_eq!(alert.url, "");
    }

    #[test]
    fn garbage_dependabot_output_is_a_parse_error_not_an_empty_success() {
        for garbage in ["", "{\"unexpected\":true}", "\"array?\""] {
            assert!(
                parse_dependabot_alerts(garbage, ALERT_DISPLAY_LIMIT).is_err(),
                "dependabot parse must fail loudly on {garbage:?}"
            );
        }
    }

    #[test]
    fn dependabot_fetch_capping_is_reported_not_hidden() {
        let rows: Vec<serde_json::Value> = (1..=3)
            .map(|n| dependabot_row(n as u64, "pkg", "low"))
            .collect();
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, truncated) = parse_dependabot_alerts(&text, 2).unwrap();
        assert_eq!(alerts.len(), 2);
        assert!(truncated);
    }

    /// Regression (hardening pass): capping used to happen before sorting,
    /// so a critical advisory arriving after the first `display_limit` rows
    /// was dropped while less severe ones survived. The full fetched window
    /// (already bounded by per_page) must be ranked, then capped.
    #[test]
    fn dependabot_cap_drops_least_severe_not_arbitrary_rows() {
        let rows = vec![
            dependabot_row(1, "low-a", "low"),
            dependabot_row(2, "low-b", "low"),
            dependabot_row(3, "critical-c", "critical"),
        ];
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, truncated) = parse_dependabot_alerts(&text, 2).unwrap();
        assert!(truncated);
        assert_eq!(alerts.len(), 2);
        // The critical alert beyond the cap survives; a low one is dropped.
        assert_eq!(alerts[0].number, 3);
        assert_eq!(alerts[0].severity, "critical");
        assert_eq!(alerts[1].number, 1);
    }

    /// Regression: severity ranking was case-sensitive, so a capitalized
    /// "HIGH" landed in the unknown bucket — sorted last and first dropped
    /// by the display cap.
    #[test]
    fn dependabot_severity_ranking_is_case_insensitive() {
        let rows = vec![
            dependabot_row(1, "a", "HIGH"),
            dependabot_row(2, "b", "Critical"),
            dependabot_row(3, "c", "low"),
        ];
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, _) = parse_dependabot_alerts(&text, 50).unwrap();
        assert_eq!(
            alerts.iter().map(|alert| alert.number).collect::<Vec<_>>(),
            vec![2, 1, 3]
        );
    }

    fn code_scanning_row(
        number: u64,
        rule_id: &str,
        security_severity: Option<&str>,
        rule_severity: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "html_url": format!("https://github.com/acme/repo/security/code-scanning/{number}"),
            "state": "open",
            "dismissed_reason": null,
            "rule": {
                "id": rule_id,
                "name": rule_id,
                "severity": rule_severity,
                "security_severity_level": security_severity,
                "description": format!("{rule_id} finding")
            },
            "tool": { "name": "CodeQL", "version": "2.20.0", "guid": null },
            "most_recent_instance": {
                "ref": "refs/heads/main",
                "state": "open",
                "message": { "text": format!("{rule_id} on main") },
                "location": {
                    "path": "src/lib.rs",
                    "start_line": 10 + number,
                    "end_line": 10 + number,
                    "start_column": 1,
                    "end_column": 8
                }
            }
        })
    }

    #[test]
    fn code_scanning_alerts_sort_worst_first() {
        let rows = vec![
            code_scanning_row(2, "js/redos", Some("medium"), "warning"),
            code_scanning_row(1, "js/clear-text-logging", Some("high"), "error"),
        ];
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, truncated) = parse_code_scanning_alerts(&text, 50).unwrap();
        assert!(!truncated);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].number, 1);
        assert_eq!(alerts[0].severity, "high");
        assert_eq!(alerts[0].rule_id, "js/clear-text-logging");
        assert_eq!(alerts[0].tool, "CodeQL");
        assert_eq!(alerts[0].path, "src/lib.rs");
        assert_eq!(alerts[0].start_line, 11);
        assert_eq!(alerts[1].severity, "medium");
    }

    #[test]
    fn code_scanning_prefers_security_severity_level() {
        let row = code_scanning_row(4, "js/sql-injection", Some("critical"), "warning");
        let text = serde_json::to_string(&vec![row]).unwrap();
        let (alerts, _) = parse_code_scanning_alerts(&text, 50).unwrap();
        assert_eq!(alerts[0].severity, "critical");
        assert_eq!(alerts[0].title, "js/sql-injection finding");
    }

    #[test]
    fn code_scanning_falls_back_to_rule_severity() {
        let row = code_scanning_row(5, "js/inefficient-regex", None, "warning");
        let text = serde_json::to_string(&vec![row]).unwrap();
        let (alerts, _) = parse_code_scanning_alerts(&text, 50).unwrap();
        assert_eq!(alerts[0].severity, "warning");
    }

    #[test]
    fn code_scanning_empty_array_is_available_success() {
        let (alerts, truncated) = parse_code_scanning_alerts("[]", 50).unwrap();
        assert!(alerts.is_empty());
        assert!(!truncated);
    }

    #[test]
    fn code_scanning_alerts_tolerate_missing_optional_fields() {
        let payload = r#"[{"number":7,"rule":{"id":"js/x"}}]"#;
        let (alerts, truncated) = parse_code_scanning_alerts(payload, 50).unwrap();
        let alert = alerts.first().expect("one alert");
        assert!(!truncated);
        assert_eq!(alert.severity, "");
        assert_eq!(alert.path, "");
        assert_eq!(alert.start_line, 0);
        assert_eq!(alert.tool, "");
        assert_eq!(alert.dismissed_reason, "");
        assert_eq!(alert.title, "js/x");
        assert_eq!(alert.url, "");
    }

    #[test]
    fn garbage_code_scanning_output_is_a_parse_error_not_an_empty_success() {
        for garbage in ["", "{\"unexpected\":true}", "\"array?\""] {
            assert!(
                parse_code_scanning_alerts(garbage, ALERT_DISPLAY_LIMIT).is_err(),
                "code-scanning parse must fail loudly on {garbage:?}"
            );
        }
    }

    #[test]
    fn code_scanning_fetch_capping_is_reported_not_hidden() {
        let rows: Vec<serde_json::Value> = (1..=3)
            .map(|n| code_scanning_row(n as u64, "js/note", None, "note"))
            .collect();
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, truncated) = parse_code_scanning_alerts(&text, 2).unwrap();
        assert_eq!(alerts.len(), 2);
        assert!(truncated);
    }

    #[test]
    fn code_scanning_cap_drops_least_severe_not_arbitrary_rows() {
        let rows = vec![
            code_scanning_row(1, "js/low-a", None, "note"),
            code_scanning_row(2, "js/low-b", None, "note"),
            code_scanning_row(3, "js/critical-c", Some("critical"), "error"),
        ];
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, truncated) = parse_code_scanning_alerts(&text, 2).unwrap();
        assert!(truncated);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].number, 3);
        assert_eq!(alerts[0].severity, "critical");
        assert_eq!(alerts[1].number, 1);
    }

    #[test]
    fn code_scanning_severity_ranking_is_case_insensitive() {
        let rows = vec![
            code_scanning_row(1, "a", Some("HIGH"), "error"),
            code_scanning_row(2, "b", Some("Critical"), "error"),
            code_scanning_row(3, "c", None, "WARNING"),
        ];
        let text = serde_json::to_string(&rows).unwrap();
        let (alerts, _) = parse_code_scanning_alerts(&text, 50).unwrap();
        assert_eq!(
            alerts.iter().map(|alert| alert.number).collect::<Vec<_>>(),
            vec![2, 1, 3]
        );
    }

    #[test]
    fn code_scanning_ghas_403_is_extracted_not_silent() {
        let output = CapturedOutput {
            stdout: br#"{"message":"Advanced Security must be enabled for this repository to use code scanning.","documentation_url":"https://docs.github.com/rest"}"#
                .to_vec(),
            stderr: b"gh: HTTP 403".to_vec(),
            success: false,
            status_code: 403,
        };
        let message = gh_api_error_message(&output);
        assert!(
            message.contains("Advanced Security must be enabled"),
            "got {message}"
        );
        assert!(message.contains("HTTP 403"), "got {message}");
    }

    #[test]
    fn code_scanning_disabled_uses_http_status_not_process_exit() {
        let output = CapturedOutput {
            stdout: br#"{"message":"Code scanning is not enabled for this repository. Please enable code scanning in the repository settings.","documentation_url":"https://docs.github.com/rest"}"#
                .to_vec(),
            stderr: b"gh: HTTP 404".to_vec(),
            success: false,
            status_code: 1,
        };
        let message = gh_api_error_message(&output);
        assert!(
            message.contains("Code scanning is not enabled"),
            "got {message}"
        );
        assert!(
            message.contains("(HTTP 404)"),
            "HTTP 404 must be reported as itself, got {message}"
        );
        assert_eq!(
            http_status_from_gh_text(&message),
            Some(404),
            "the formatted line must not parse as HTTP 1, got {message}"
        );
        assert!(
            !message.contains("(HTTP 1)"),
            "process exit must not be reported as HTTP status, got {message}"
        );
    }

    #[test]
    fn json_api_message_omits_http_suffix_when_stderr_has_no_status() {
        let output = CapturedOutput {
            stdout: br#"{"message":"Code scanning is not enabled for this repository."}"#.to_vec(),
            stderr: b"gh: failed to parse".to_vec(),
            success: false,
            status_code: 1,
        };
        let message = gh_api_error_message(&output);
        assert_eq!(message, "Code scanning is not enabled for this repository.");
        assert!(
            !message.contains("(HTTP 1)"),
            "absent HTTP status must not fall back to the process exit, got {message}"
        );
    }

    #[test]
    fn http_status_from_gh_text_rejects_process_exit_and_protocol_lookalikes() {
        let cases: &[(&str, Option<u16>)] = &[
            ("gh: HTTP 404", Some(404)),
            ("http 403", Some(403)),
            ("GH: HTTP 429 rate limit", Some(429)),
            ("HTTP 500 trailing", Some(500)),
            ("HTTP 1.1", None),
            ("HTTP 4040", None),
            ("HTTP 000", None),
            ("HTTP 099", None),
            ("HTTP 600", None),
            ("HTTP 42", None),
            ("HTTPS 443", None),
            ("http://example.com/404", None),
            ("https://docs.github.com/rest", None),
            ("", None),
            ("exit 1", None),
            ("gh: HTTP/1.1 404", Some(404)),
            ("HTTP/2 403", Some(403)),
            ("HTTP/1.0 429 rate limit", Some(429)),
            ("HTTP  404", Some(404)),
            ("HTTP\t503", Some(503)),
            ("HTTP/3  502", Some(502)),
            ("HTTP 1", None),
            ("(HTTP 1)", None),
            ("failed (HTTP 1)", None),
            ("HTTP 1)", None),
            ("not enabled (HTTP 404)", Some(404)),
            ("(HTTP 404)", Some(404)),
        ];
        for (text, expected) in cases {
            assert_eq!(
                http_status_from_gh_text(text),
                *expected,
                "http_status_from_gh_text({text:?})"
            );
        }
    }

    #[test]
    fn http_status_from_gh_text_fuzz_never_panics_or_invents_codes() {
        // Simple LCG — deterministic, no extra deps, covers binary noise.
        let mut state: u64 = 0xC0FFEE_u64;
        for _ in 0..10_000 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (state % 257) as usize;
            let mut bytes = Vec::with_capacity(len);
            for _ in 0..len {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                bytes.push((state >> 33) as u8);
            }
            let text = String::from_utf8_lossy(&bytes);
            if let Some(code) = http_status_from_gh_text(&text) {
                assert!(
                    (100..=599).contains(&code),
                    "invented HTTP status {code} from {bytes:?}"
                );
            }
        }
    }

    #[test]
    fn unavailable_reason_matrix_covers_status_and_product_disabled() {
        use GithubUnavailableReason::*;
        let cases: &[(&str, bool, bool, Option<&str>, GithubUnavailableReason)] = &[
            ("local-only", false, true, None, NotGithubRemote),
            ("no-cli", true, false, Some("gh missing"), CliMissing),
            (
                "ghas-403",
                true,
                true,
                Some("Advanced Security must be enabled for this repository to use code scanning. (HTTP 403)"),
                ProductDisabled,
            ),
            (
                "scope-403",
                true,
                true,
                Some("Resource not accessible by integration (HTTP 403)"),
                Forbidden,
            ),
            (
                "code-scanning-404",
                true,
                true,
                Some("Code scanning is not enabled for this repository. (HTTP 404)"),
                ProductDisabled,
            ),
            (
                "no-analysis-found",
                true,
                true,
                Some("no analysis found"),
                ProductDisabled,
            ),
            (
                "no-analysis-found-404",
                true,
                true,
                Some("no analysis found (HTTP 404)"),
                ProductDisabled,
            ),
            (
                "no-analysis-found-exit-spliced-as-http-1",
                true,
                true,
                Some("no analysis found (HTTP 1)"),
                ProductDisabled,
            ),
            (
                "rate-limit",
                true,
                true,
                Some("API rate limit exceeded (HTTP 429)"),
                RateLimited,
            ),
            (
                "empty-stderr",
                true,
                true,
                Some(""),
                Unknown,
            ),
            (
                "no-error",
                true,
                true,
                None,
                Unknown,
            ),
            (
                "dependabot-disabled",
                true,
                true,
                Some("Dependabot alerts are disabled (HTTP 403)"),
                ProductDisabled,
            ),
            (
                "transport-502",
                true,
                true,
                Some("Bad Gateway (HTTP 502)"),
                Transport,
            ),
        ];
        for (label, is_remote, cli, error, expected) in cases {
            assert_eq!(
                classify_github_unavailable(*is_remote, *cli, *error),
                *expected,
                "{label}"
            );
        }
    }

    #[test]
    fn http_status_prefers_stderr_and_never_uses_process_exit() {
        let output = CapturedOutput {
            stdout: b"HTTP 500 in a comment".to_vec(),
            stderr: b"gh: HTTP 404".to_vec(),
            success: false,
            status_code: 1,
        };
        assert_eq!(http_status_from_gh_output(&output), Some(404));
        let exit_only = CapturedOutput {
            stdout: Vec::new(),
            stderr: b"gh: failed".to_vec(),
            success: false,
            status_code: 1,
        };
        assert_eq!(http_status_from_gh_output(&exit_only), None);
    }

    #[test]
    fn json_status_field_is_used_when_stderr_has_no_http() {
        let output = CapturedOutput {
            stdout: br#"{"message":"Code scanning is not enabled for this repository.","documentation_url":"https://docs.github.com/rest","status":"404"}"#
                .to_vec(),
            stderr: b"gh: failed to parse".to_vec(),
            success: false,
            status_code: 1,
        };
        let message = gh_api_error_message(&output);
        assert_eq!(
            message,
            "Code scanning is not enabled for this repository. (HTTP 404)"
        );
        let numeric = CapturedOutput {
            stdout: br#"{"message":"Not Found","status":404}"#.to_vec(),
            stderr: Vec::new(),
            success: false,
            status_code: 1,
        };
        assert_eq!(gh_api_error_message(&numeric), "Not Found (HTTP 404)");
        let process_exit_status = CapturedOutput {
            stdout: br#"{"message":"boom","status":1}"#.to_vec(),
            stderr: Vec::new(),
            success: false,
            status_code: 1,
        };
        assert_eq!(gh_api_error_message(&process_exit_status), "boom");
        let alerts = CapturedOutput {
            stdout: br#"[{"status":"404","message":"not an error object"}]"#.to_vec(),
            stderr: b"gh: failed".to_vec(),
            success: false,
            status_code: 1,
        };
        assert_eq!(gh_api_error_message(&alerts), "gh: failed");
    }

    /// Error text surfaced from gh is tail-capped: a chatty failure cannot
    /// ship megabytes of stderr into reports and warnings.
    #[test]
    fn oversized_gh_errors_are_tail_capped_on_char_boundaries() {
        let big = "x".repeat(MAX_GH_ERROR_BYTES * 3);
        let capped = bounded_error(big.clone());
        assert!(capped.len() <= MAX_GH_ERROR_BYTES + 4); // boundary slack only
        assert!(big.ends_with(capped.trim_end()), "tail must be kept");

        // Multibyte characters are not split mid-codepoint.
        let multibyte = "é".repeat(MAX_GH_ERROR_BYTES); // 2 bytes each
        let capped = bounded_error(multibyte);
        assert!(!capped.contains('\u{FFFD}') || capped.is_empty());

        let output = CapturedOutput {
            stdout: Vec::new(),
            stderr: format!(
                "{}\nreal reason at the end",
                "y".repeat(MAX_GH_ERROR_BYTES * 2)
            )
            .into_bytes(),
            success: false,
            status_code: 1,
        };
        let message = gh_api_error_message(&output);
        assert!(
            message.len() <= MAX_GH_ERROR_BYTES + 8,
            "error message must stay bounded, got {}",
            message.len()
        );
        assert!(message.ends_with("real reason at the end"));
    }

    #[test]
    fn bounded_error_passes_small_messages_through() {
        assert_eq!(bounded_error("short".into()), "short");
        assert_eq!(bounded_error(String::new()), "");
    }

    #[test]
    fn release_list_parses_tags_drafts_and_generates_urls() {
        let json = br#"[
            {
                "tagName": "v1.2.0",
                "name": "Version 1.2.0",
                "isDraft": false,
                "isPrerelease": false,
                "isLatest": true,
                "publishedAt": "2026-08-25T01:00:00Z",
                "createdAt": "2026-08-25T00:30:00Z",
                "url": "https://github.com/acme/gitpulse/releases/tag/v1.2.0"
            },
            {
                "tagName": "v1.3.0-rc.1",
                "name": "Release Candidate 1",
                "isDraft": false,
                "isPrerelease": true,
                "isLatest": false,
                "publishedAt": "2026-08-25T02:00:00Z",
                "createdAt": "2026-08-25T01:30:00Z",
                "url": ""
            },
            {
                "tagName": "",
                "name": "Draft Next",
                "isDraft": true,
                "isPrerelease": false,
                "isLatest": false,
                "publishedAt": null,
                "createdAt": "2026-08-25T03:00:00Z"
            }
        ]"#;
        let (releases, truncated) =
            parse_release_list(json, "https://github.com/acme/gitpulse", 50).unwrap();
        assert!(!truncated);
        assert_eq!(releases.len(), 3);

        let r0 = &releases[0];
        assert_eq!(r0.tag_name, "v1.2.0");
        assert_eq!(r0.name, "Version 1.2.0");
        assert!(!r0.is_draft);
        assert!(!r0.is_prerelease);
        assert!(r0.is_latest);
        assert_eq!(r0.published_at, "2026-08-25T01:00:00Z");
        assert_eq!(
            r0.url,
            "https://github.com/acme/gitpulse/releases/tag/v1.2.0"
        );

        let r1 = &releases[1];
        assert_eq!(r1.tag_name, "v1.3.0-rc.1");
        assert!(r1.is_prerelease);
        assert!(!r1.is_latest);
        assert_eq!(
            r1.url,
            "https://github.com/acme/gitpulse/releases/tag/v1.3.0-rc.1"
        );

        let r2 = &releases[2];
        assert!(r2.is_draft);
        assert_eq!(r2.published_at, "");
        assert_eq!(r2.url, "https://github.com/acme/gitpulse/releases");
    }

    #[test]
    fn release_fetch_capping_is_reported_not_hidden() {
        let rows: Vec<serde_json::Value> = (1..=5)
            .map(|n| {
                serde_json::json!({
                    "tagName": format!("v1.0.{n}"),
                    "name": format!("Release {n}"),
                    "isDraft": false,
                    "isPrerelease": false,
                    "isLatest": n == 5,
                    "publishedAt": "2026-08-25T00:00:00Z",
                    "createdAt": "2026-08-25T00:00:00Z"
                })
            })
            .collect();
        let json = serde_json::to_vec(&rows).unwrap();
        let (releases, truncated) =
            parse_release_list(&json, "https://github.com/acme/gitpulse", 3).unwrap();
        assert_eq!(releases.len(), 3);
        assert!(truncated);
    }

    #[test]
    fn garbage_release_output_is_a_parse_error_not_an_empty_success() {
        for garbage in [
            &b""[..],
            b"gh: error\n[]",
            b"\xef\xbb\xbf[]",
            b"{\"unexpected\":true}",
        ] {
            assert!(
                parse_release_list(garbage, "https://github.com/acme/gitpulse", 50).is_err(),
                "release parse must fail loudly on {:?}",
                String::from_utf8_lossy(garbage)
            );
        }
    }

    /// Regression (live-verified against gh 2.95): `gh api` has no `--repo`
    /// flag, so appending [`gh_repo_flags`] to the Dependabot fetch failed
    /// every call with "unknown flag". Hostname pinning stays, and only for
    /// non-github.com hosts.
    #[test]
    fn gh_api_calls_are_hostname_pinned_and_never_carry_repo_flag() {
        let dot_com = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        assert!(api_host_flags(&dot_com).is_empty());

        let ghes = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        assert_eq!(
            api_host_flags(&ghes),
            vec!["--hostname".to_string(), "acme.ghe.com".to_string()]
        );
        assert!(!api_host_flags(&ghes).contains(&"--repo".to_string()));
    }

    /// Regression (live-verified against gh 2.95): `url` is not a
    /// `gh release list` JSON field; requesting it failed the whole listing
    /// with "Unknown JSON field", degrading every release panel into an
    /// error. The field set must stay within gh's documented fields; URLs
    /// are rebuilt by `parse_release_list` from tags instead.
    #[test]
    fn release_listing_requests_only_supported_json_fields() {
        const SUPPORTED: &[&str] = &[
            "createdAt",
            "isDraft",
            "isImmutable",
            "isLatest",
            "isPrerelease",
            "name",
            "publishedAt",
            "tagName",
        ];
        let args = release_list_leading_args("51");
        let json_pos = args
            .iter()
            .position(|arg| arg == "--json")
            .expect("--json flag present");
        let fields: Vec<&str> = args[json_pos + 1].split(',').collect();
        assert!(!fields.is_empty(), "at least one JSON field is requested");
        for field in fields {
            assert!(
                SUPPORTED.contains(&field),
                "field '{field}' is not a gh release list JSON field; fetching would fail"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Stress: parsers must survive hostile shapes at scale without panicking,
    // laundering garbage into success, or running unbounded.
    // -----------------------------------------------------------------------

    /// A deterministic pseudo-random byte generator (no external deps, fully
    /// reproducible failures).
    struct Lcg(u64);
    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
    }

    /// Fuzz-ish sweep: thousands of mutated/truncated/corrupted inputs across
    /// every parser must return Err (or valid data), never panic. Intact
    /// seeds are asserted first, so the corpus demonstrably exercises both
    /// outcomes.
    #[test]
    fn stress_parsers_survive_corrupted_inputs_without_panicking() {
        let seed_prs = serde_json::to_vec(&serde_json::json!([{
            "number": 1, "title": "t", "state": "OPEN", "headRefName": "f",
            "baseRefName": "m", "url": "u", "isDraft": false,
            "statusCheckRollup": [{"state": "SUCCESS"}]
        }]))
        .unwrap();
        let seed_runs = serde_json::to_vec(&serde_json::json!([{
            "databaseId": 1, "name": "n", "status": "s",
            "conclusion": "c", "headBranch": "b", "url": "u",
            "createdAt": "t", "displayTitle": "d"
        }]))
        .unwrap();
        let seed_alert = serde_json::to_string(&vec![dependabot_row(1, "p", "high")]).unwrap();
        let seed_code_scanning = serde_json::to_string(&vec![code_scanning_row(
            1,
            "js/redos",
            Some("high"),
            "error",
        )])
        .unwrap();

        // Intact inputs parse cleanly on all parsers.
        assert!(parse_pr_list(&seed_prs, 50).is_ok());
        assert!(parse_workflow_runs(&seed_runs, 20).is_ok());
        assert!(parse_dependabot_alerts(&seed_alert, 50).is_ok());
        assert!(parse_code_scanning_alerts(&seed_code_scanning, 50).is_ok());

        let seeds: Vec<Vec<u8>> = vec![
            seed_prs,
            seed_runs,
            seed_alert.into_bytes(),
            seed_code_scanning.into_bytes(),
        ];
        let mut rng = Lcg(0x0061_7564_6974_6f72);
        for iteration in 0..4000usize {
            let mut payload = seeds[iteration % seeds.len()].clone();
            // Corrupt: truncate at a random offset and/or splice random bytes.
            let cut = (rng.next_u64() as usize) % (payload.len() + 1);
            payload.truncate(cut);
            if rng.next_u64().is_multiple_of(2) {
                let inject = (rng.next_u64() as usize) % 32;
                for _ in 0..inject {
                    payload.push((rng.next_u64() % 256) as u8);
                }
            }
            // Every outcome is acceptable except a panic or a false success:
            // a capped list must carry the truncation flag, always.
            if let Ok((prs, truncated)) = parse_pr_list(&payload, 50) {
                assert!(truncated || prs.len() <= 50);
            }
            let _ = parse_workflow_runs(&payload, 20);
            let lossy = String::from_utf8_lossy(&payload);
            let _ = parse_dependabot_alerts(&lossy, 50);
            let _ = parse_code_scanning_alerts(&lossy, 50);
        }
    }

    /// Large-but-bounded payloads: 20k PRs / runs / alerts parse, cap, sort,
    /// and flag truncation within a generous wall-clock bound.
    #[test]
    fn stress_large_listings_parse_cap_and_stay_bounded() {
        let started = std::time::Instant::now();

        let prs_json: Vec<serde_json::Value> = (1..=20_000usize)
            .map(|n| {
                serde_json::json!({
                    "number": n, "title": format!("PR #{n} — {}", "detail".repeat(3)),
                    "state": "OPEN", "headRefName": format!("feature/branch-{n}"),
                    "baseRefName": "main", "url": "", "isDraft": n % 2 == 0,
                    "statusCheckRollup": [{"state": "SUCCESS"}, {"conclusion": "FAILURE"}]
                })
            })
            .collect();
        let text = serde_json::to_vec(&prs_json).unwrap();
        let (prs, truncated) = parse_pr_list(&text, PR_DISPLAY_LIMIT).unwrap();
        assert_eq!(prs.len(), PR_DISPLAY_LIMIT);
        assert!(truncated);
        // Failure wins regardless of position in the fetched window.
        assert!(prs.iter().any(|pr| pr.ci_status == "failure"));

        let alerts_json: Vec<serde_json::Value> = (1..=20_000usize)
            .map(|n| dependabot_row(n as u64, "pkg", ["low", "high", "critical"][n % 3]))
            .collect();
        let text = serde_json::to_string(&alerts_json).unwrap();
        let (alerts, truncated) = parse_dependabot_alerts(&text, ALERT_DISPLAY_LIMIT).unwrap();
        assert_eq!(alerts.len(), ALERT_DISPLAY_LIMIT);
        assert!(truncated);
        // Worst-first ordering survives the scale.
        assert_eq!(alerts[0].severity, "critical");

        let code_scanning_json: Vec<serde_json::Value> = (1..=20_000usize)
            .map(|n| {
                let (security, rule) = match n % 3 {
                    0 => (Some("critical"), "error"),
                    1 => (Some("high"), "error"),
                    _ => (None, "note"),
                };
                code_scanning_row(n as u64, "js/rule", security, rule)
            })
            .collect();
        let text = serde_json::to_string(&code_scanning_json).unwrap();
        let (alerts, truncated) = parse_code_scanning_alerts(&text, ALERT_DISPLAY_LIMIT).unwrap();
        assert_eq!(alerts.len(), ALERT_DISPLAY_LIMIT);
        assert!(truncated);
        assert_eq!(alerts[0].severity, "critical");

        let releases_json: Vec<serde_json::Value> = (1..=5_000usize)
            .map(|n| {
                serde_json::json!({
                    "tagName": format!("v1.0.{n}/build {n}<x>"),
                    "name": format!("Release {n}"), "isDraft": false,
                    "isPrerelease": true, "isLatest": n == 5_000,
                    "publishedAt": null, "createdAt": null
                })
            })
            .collect();
        let text = serde_json::to_vec(&releases_json).unwrap();
        let (releases, truncated) =
            parse_release_list(&text, "https://github.com/a/r", RELEASE_DISPLAY_LIMIT).unwrap();
        assert_eq!(releases.len(), RELEASE_DISPLAY_LIMIT);
        assert!(truncated);
        assert!(releases.iter().all(|release| release
            .url
            .starts_with("https://github.com/a/r/releases/tag/v1.0.")));

        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(30)),
            "stress parsing must stay bounded, took {:?}",
            started.elapsed()
        );
    }

    /// The remote-URL parser under an adversarial matrix: every hostile
    /// shape must refuse, every ordinary shape must keep working, across a
    /// few thousand mutations — no panics, no half-parsed trust decisions.
    #[test]
    fn stress_remote_parser_matrix_stays_total_and_safe() {
        let hostile = [
            "",
            "   ",
            "\u{0}",
            "https://",
            "https://github.com",
            "https://github.com/",
            "https://github.com//",
            "https:///acme/repo",
            "git@",
            "git@:",
            "git@:/repo",
            "git@github.com:",
            "git@github.com:/",
            "ssh://",
            "ssh://github.com",
            "ssh://git@github.com:/acme/repo",
            "ftp://github.com/acme/repo",
            "https://github.com:acme/repo",
            "https://user:pass@github.com/acme/repo",
            "https://github.com/acme/repo/extra/deep/path",
        ];
        for url in hostile {
            // Refusal or a well-formed ref; never a panic, never a ref with
            // whitespace/flag-shaped/dot components inside.
            if let Some(parsed) = parse_github_remote_url(url) {
                for component in [&parsed.host, &parsed.owner, &parsed.name] {
                    assert!(!component.is_empty());
                    assert!(!component.starts_with('-'));
                    assert!(!component.starts_with('.'));
                    assert!(!component.contains(':'));
                    assert!(!component
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control()));
                }
            }
        }

        let mut rng = Lcg(42);
        let base = b"https://github.com/acme/repo.git";
        let mut accepted = 0;
        for _ in 0..2000 {
            let mut url = base.to_vec();
            let cut = (rng.next_u64() as usize) % (base.len() + 1);
            url.truncate(cut);
            let inject = (rng.next_u64() as usize) % 8;
            let alphabet = b" -/.:@abc\x7f\x01";
            for _ in 0..inject {
                url.push(alphabet[(rng.next_u64() as usize) % alphabet.len()]);
            }
            let candidate = String::from_utf8_lossy(&url);
            if let Some(parsed) = parse_github_remote_url(candidate.trim()) {
                accepted += 1;
                for component in [&parsed.host, &parsed.owner, &parsed.name] {
                    assert!(!component.starts_with('-'));
                    assert!(!component
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control()));
                }
            }
        }
        let _ = accepted; // both outcomes are fine; panics are not
    }

    /// pick_github_remote at scale: hundreds of remotes with mixed markers
    /// resolve deterministically and origin still wins.
    #[test]
    fn stress_many_remotes_resolve_deterministically() {
        let mut lines = Vec::new();
        for i in 0..500 {
            lines.push(format!("r{i}\thttps://github.com/o{i}/r{i}.git (fetch)"));
            lines.push(format!("r{i}\thttps://github.com/o{i}/r{i}.git (push)"));
        }
        lines.push("origin\thttps://github.com/winner/origin.git (fetch)".into());
        lines.push("origin\thttps://github.com/winner/origin.git (push)".into());
        let picked = pick_github_remote(&lines.join("\n")).expect("origin wins");
        assert_eq!(picked.slug(), "winner/origin");
    }

    /// A `gh` on PATH that rejects `--hostname` the way the real one does
    /// (`unknown flag: --hostname`, verified against gh 2.102.0) and logs every
    /// argv it is handed into `log_dir`. Returns `(log_dir, stub_path)`.
    ///
    /// Writing one file per subcommand pair (`pr_list.log`, `issue_list.log`,
    /// ...) on Windows avoids `ERROR_SHARING_VIOLATION` when
    /// `load_github_context` spawns four concurrent `gh` calls against `cmd.exe`.
    fn install_fake_gh(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let log_dir = dir.join("argv-logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let unix_log = log_dir.join("unix.log");
        let unix_sh = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> {log}\n\
             case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac\n\
             if [ \"$1\" = api ]; then\n\
               for a in \"$@\"; do [ \"$a\" = --repo ] && {{ echo 'unknown flag: --repo' >&2; exit 1; }}; done\n\
               if [ \"$2\" = graphql ]; then\n\
                 echo '{{\"data\":{{\"repository\":{{\"pullRequests\":{{\"totalCount\":0,\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}},\"issues\":{{\"totalCount\":0,\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}},\"releases\":{{\"totalCount\":0,\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}}}}}}}}'\n\
               else\n\
                 echo '{{\"total_count\":0,\"workflow_runs\":[],\"workflows\":[]}}'\n\
               fi\n\
               exit 0\n\
             fi\n\
             for a in \"$@\"; do [ \"$a\" = --hostname ] && {{ echo 'unknown flag: --hostname' >&2; exit 1; }}; done\n\
             echo '[]'\n",
            log = crate::test_support::sh_quote(&unix_log)
        );
        let windows_cmd = format!(
            "@echo off\r\n\
             setlocal EnableExtensions\r\n\
             set \"LOGDIR={log_dir}\"\r\n\
             setlocal EnableDelayedExpansion\r\n\
             set \"FIRST=%~1\"\r\n\
             set \"SECOND=%~2\"\r\n\
             if \"!FIRST!\"==\"--version\" (\r\n\
               echo gh version 2.102.0\r\n\
               exit /b 0\r\n\
             )\r\n\
             set \"LINE=\"\r\n\
             set \"BAD=0\"\r\n\
             :loop\r\n\
             set \"RAW=%1\"\r\n\
             if not defined RAW goto done\r\n\
             set \"ARG=%~1\"\r\n\
             if \"!ARG!\"==\"--hostname\" set \"BAD=1\"\r\n\
             if defined LINE (\r\n\
               set \"LINE=!LINE! !ARG!\"\r\n\
             ) else (\r\n\
               set \"LINE=!ARG!\"\r\n\
             )\r\n\
             shift\r\n\
             goto loop\r\n\
             :done\r\n\
             >> \"!LOGDIR!\\!FIRST!_!SECOND!.log\" echo(!LINE!\r\n\
             if \"!BAD!\"==\"1\" (\r\n\
               echo unknown flag: --hostname 1>&2\r\n\
               exit /b 1\r\n\
             )\r\n\
             echo []\r\n",
            log_dir = crate::test_support::plain_git_path(&log_dir).display()
        );
        let bin = dir.join("bin");
        let stub = crate::test_support::write_path_stub(&bin, "gh", &unix_sh, &windows_cmd);
        (log_dir, stub)
    }

    fn read_fake_gh_logs(log_dir: &std::path::Path) -> String {
        let mut paths: Vec<_> = std::fs::read_dir(log_dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("log"))
            .collect();
        paths.sort();
        let mut combined = String::new();
        for path in paths {
            let text = std::fs::read_to_string(&path).unwrap();
            combined.push_str(&text.replace("\r\n", "\n"));
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
        }
        combined
    }

    /// Every repo-context call against a GHES remote must pin the host through
    /// `--repo HOST/OWNER/REPO`; `gh pr/issue/run/release` have no
    /// `--hostname` flag, so one in the argv fails the whole panel.
    #[test]
    fn ghes_remote_calls_pin_the_host_inside_repo_and_never_pass_hostname() {
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let (log_dir, _) = install_fake_gh(fixture.path());
        let path = crate::test_support::prepend_path_dir(&fixture.path().join("bin"));
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = crate::test_support::git_repo();
        crate::test_support::git_in(
            repo.path(),
            &["remote", "add", "origin", "https://acme.ghe.com/o/r.git"],
        );

        let ctx = load_github_context(repo.path().to_str().unwrap());
        assert!(ctx.available, "GHES context must load: {:?}", ctx.error);
        assert!(ctx.warnings.is_empty(), "{:?}", ctx.warnings);
        checkout_pull_request(
            repo.path().to_str().unwrap(),
            &discover_github_remote(repo.path().to_str().unwrap())
                .unwrap()
                .unwrap(),
            7,
        )
        .expect("checkout must not be rejected for --hostname");

        let calls = read_fake_gh_logs(&log_dir);
        assert!(
            calls
                .lines()
                .any(|l| l.starts_with("api graphql") && l.contains("--hostname acme.ghe.com")),
            "`gh api graphql` was not pinned with --hostname acme.ghe.com:\n{calls}"
        );
        assert!(
            calls
                .lines()
                .any(|l| l.starts_with("api repos/o/r/actions/runs")
                    && l.contains("--hostname acme.ghe.com")),
            "`gh api repos/o/r/actions/runs` was not pinned with --hostname acme.ghe.com:\n{calls}"
        );
        assert!(
            calls
                .lines()
                .any(|l| l.starts_with("pr checkout") && l.contains("--repo acme.ghe.com/o/r")),
            "`gh pr checkout` was not pinned with --repo acme.ghe.com/o/r:\n{calls}"
        );
        for line in calls.lines() {
            if line.starts_with("api ") {
                assert!(
                    !line.contains("--repo"),
                    "`gh api` must not pass --repo: {line}"
                );
            } else if !line.starts_with("--version") {
                assert!(
                    !line.contains("--hostname"),
                    "non-api gh command must not pass --hostname: {line}"
                );
            }
        }
    }

    #[test]
    fn a_403_rate_limit_is_rate_limited_but_a_scope_403_stays_forbidden() {
        for msg in [
            "API rate limit exceeded for user ID 1. (HTTP 403)",
            "You have exceeded a secondary rate limit. Please wait a few minutes (HTTP 403)",
            "You have triggered an abuse detection mechanism (HTTP 403)",
        ] {
            assert_eq!(
                classify_github_unavailable(true, true, Some(msg)),
                GithubUnavailableReason::RateLimited,
                "{msg}"
            );
        }
        assert_eq!(
            classify_github_unavailable(
                true,
                true,
                Some("Resource not accessible by personal access token (HTTP 403)")
            ),
            GithubUnavailableReason::Forbidden
        );
    }

    #[test]
    fn rate_limit_wait_comes_from_retry_after_reset_or_prose() {
        assert_eq!(rate_limit_wait_secs("Retry-After: 60", 0), Some(60));
        assert_eq!(
            rate_limit_wait_secs("X-RateLimit-Reset: 1700000100", 1700000000),
            Some(100)
        );
        assert_eq!(
            rate_limit_wait_secs("reset in the past x-ratelimit-reset: 5", 10),
            Some(0)
        );
        assert_eq!(
            rate_limit_wait_secs("please try again in 2 minutes", 0),
            Some(120)
        );
        assert_eq!(rate_limit_wait_secs("Please wait a few minutes", 0), None);
    }

    #[test]
    fn a_fork_pull_request_is_marked_cross_repository_with_its_owner() {
        let json = br#"[
            {"number":1,"title":"fork","state":"OPEN","headRefName":"main","baseRefName":"main",
             "url":"u","isDraft":false,"statusCheckRollup":[],"isCrossRepository":true,
             "headRepositoryOwner":{"id":"X","login":"contrib"}},
            {"number":2,"title":"same","state":"OPEN","headRefName":"feat","baseRefName":"main",
             "url":"u","isDraft":false,"statusCheckRollup":[],"isCrossRepository":false,
             "headRepositoryOwner":{"id":"Y","login":"acme"}},
            {"number":3,"title":"old gh","state":"OPEN","headRefName":"x","baseRefName":"main",
             "url":"u","isDraft":false,"statusCheckRollup":[]}
        ]"#;
        let (prs, _) = parse_pr_list(json, 10).unwrap();
        assert!(prs[0].is_cross_repository);
        assert_eq!(prs[0].head_owner, "contrib");
        assert!(!prs[1].is_cross_repository);
        assert!(!prs[2].is_cross_repository);
        assert_eq!(prs[2].head_owner, "");
    }

    /// `gh --version` ran before every GitHub call, the live run poll
    /// included. The answer changes only with the binary.
    #[test]
    fn the_gh_probe_runs_once_per_binary_not_once_per_call() {
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let (_, gh) = install_fake_gh(fixture.path());
        let path = crate::test_support::prepend_path_dir(&fixture.path().join("bin"));
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        GH_PROBES.clear();
        let probes = || {
            let (_, labels) = crate::engine::process::spawn_labels_during(|| {
                for _ in 0..5 {
                    assert!(matches!(probe_gh_cli(), ToolProbe::Present(_)));
                }
            });
            labels.len()
        };
        assert_eq!(probes(), 1, "five calls, one `gh --version`");
        // The binary changes (a longer script): the cached answer is dropped.
        let mut script = std::fs::read_to_string(&gh).unwrap();
        #[cfg(unix)]
        script.push_str("# upgraded\n");
        #[cfg(windows)]
        script.push_str("rem upgraded\r\n");
        std::fs::write(&gh, script).unwrap();
        assert_eq!(probes(), 1, "an upgraded gh is probed again");
    }

    /// The flake this pins: `a_gh_probe_that_never_ran_...` clears the cache,
    /// then asks five surfaces in turn with `gh --version` refused on its
    /// thread. Any other test that probes `gh` meanwhile (the runs-report
    /// tests do, before they reach the remote) leaves a `Present` answer in
    /// the shared cache, and the next surface was answered by the real `gh`
    /// past the refusal. A refusal forced on this thread must reach the spawn
    /// whatever the cache holds.
    #[test]
    fn a_forced_probe_failure_is_not_answered_from_a_warm_cache() {
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let _ = install_fake_gh(fixture.path());
        let path = crate::test_support::prepend_path_dir(&fixture.path().join("bin"));
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        GH_PROBES.clear();
        // Another test's probe, as it would leave the cache.
        assert!(matches!(probe_gh_cli(), ToolProbe::Present(_)));
        let refused =
            crate::engine::process::with_forced_spawn_failure_of("--version", probe_gh_cli);
        assert!(
            matches!(refused, ToolProbe::NotRun(_)),
            "a refused `gh --version` was answered from the cache: {refused:?}"
        );
        // The refusal did not evict the real answer, and nothing it saw was kept.
        assert!(matches!(probe_gh_cli(), ToolProbe::Present(_)));
    }

    /// A full first page (100 newest rows, all low) hides a critical alert
    /// beyond it. Ranking the fetched rows cannot find it; asking by severity
    /// does.
    #[cfg(unix)]
    #[test]
    fn a_critical_alert_beyond_the_first_page_is_still_ranked_first() {
        use std::os::unix::fs::PermissionsExt;
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let bin = fixture.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = "#!/bin/sh
case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac
case \"$*\" in
  *severity=critical*) printf '[{\"number\":9001,\"security_vulnerability\":{\"severity\":\"critical\"}}]';;
  *severity=low*) i=1; printf '['; while [ $i -le 60 ]; do [ $i -gt 1 ] && printf ','; printf '{\"number\":%s,\"security_vulnerability\":{\"severity\":\"low\"}}' $i; i=$((i+1)); done; printf ']';;
  *severity=*) printf '[]';;
  *) i=1; printf '['; while [ $i -le 100 ]; do [ $i -gt 1 ] && printf ','; printf '{\"number\":%s,\"security_vulnerability\":{\"severity\":\"low\"}}' $i; i=$((i+1)); done; printf ']';;
esac
";
        std::fs::write(bin.join("gh"), script).unwrap();
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        let repo = crate::test_support::git_repo();
        crate::test_support::git_in(
            repo.path(),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );

        let report = load_dependabot_alerts(repo.path().to_str().unwrap());
        assert!(report.available, "{:?}", report.error);
        assert_eq!(report.alerts[0].number, 9001, "the critical alert leads");
        assert_eq!(report.alerts[0].severity, "critical");
        assert!(report.truncated, "more than the cap exist");
        assert_eq!(report.alerts.len(), ALERT_DISPLAY_LIMIT);
    }

    /// A fake `gh` whose answer to a full first page (100 low rows) is fixed
    /// and whose per-severity answers are `severity_cases` (shell `case` arms
    /// keyed on `*severity=<tier>*`). Returns the fixture dir (kept alive by
    /// the caller) and the `PATH` that reaches it.
    #[cfg(unix)]
    fn fake_alert_gh(severity_cases: &str) -> (tempfile::TempDir, String) {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::TempDir::new().unwrap();
        let bin = fixture.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = format!(
            "#!/bin/sh
case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac
case \"$*\" in
{severity_cases}
  *severity=*) printf '[]';;
  *) i=1; printf '['; while [ $i -le 100 ]; do [ $i -gt 1 ] && printf ','; printf '{{\"number\":%s,\"security_vulnerability\":{{\"severity\":\"low\"}}}}' $i; i=$((i+1)); done; printf ']';;
esac
"
        );
        std::fs::write(bin.join("gh"), script).unwrap();
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        (fixture, path)
    }

    #[cfg(unix)]
    fn github_remote_repo() -> tempfile::TempDir {
        let repo = crate::test_support::git_repo();
        crate::test_support::git_in(
            repo.path(),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        repo
    }

    /// Dependabot has four severity tiers. Asked one after another, a slow
    /// answer from each (45 s each, 4.2 s on average in the field) added up to
    /// the whole of the wait; asked together, up to three at a time, they take
    /// two rounds. Four tiers of one second each finish in about two seconds,
    /// where a sequential fetch needs four.
    #[cfg(unix)]
    #[test]
    fn severity_tiers_are_fetched_concurrently_not_one_after_another() {
        let serial = crate::harness::sidecar::test_serial();
        let (_fixture, path) = fake_alert_gh("  *severity=*) sleep 1; printf '[]';;");
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = github_remote_repo();

        let started = std::time::Instant::now();
        let report = load_dependabot_alerts(repo.path().to_str().unwrap());
        let elapsed = started.elapsed();
        assert!(report.available, "{:?}", report.error);
        assert!(
            elapsed < crate::test_support::env::coverage_relaxed(Duration::from_millis(3200)),
            "four one-second tiers took {elapsed:?}; a sequential fetch needs 4 s"
        );
    }

    /// One tier failing (a 502 on `high`) used to discard the tiers already
    /// fetched, so the Health view said "could not fetch Dependabot alerts"
    /// next to a critical alert that had been read successfully.
    #[cfg(unix)]
    #[test]
    fn a_failing_tier_no_longer_discards_the_other_tiers() {
        let serial = crate::harness::sidecar::test_serial();
        let (_fixture, path) = fake_alert_gh(
            "  *severity=critical*) printf '[{\"number\":9001,\"security_vulnerability\":{\"severity\":\"critical\"}}]';;
  *severity=high*) echo 'gh: HTTP 502 Bad Gateway' >&2; exit 1;;",
        );
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = github_remote_repo();

        let report = load_dependabot_alerts(repo.path().to_str().unwrap());
        assert!(
            report.available,
            "one failed tier is not an unavailable fetch: {:?}",
            report.error
        );
        assert_eq!(report.alerts[0].number, 9001, "the critical alert is kept");
        assert!(report.truncated, "a list missing a tier is a lower bound");
    }

    /// The failed tier is named, on both reports, so the UI can say which
    /// severities it could not read instead of showing a short list as whole.
    #[cfg(unix)]
    #[test]
    fn a_failed_tier_is_named_on_the_report() {
        let serial = crate::harness::sidecar::test_serial();
        let (_fixture, path) = fake_alert_gh(
            "  *severity=critical*) printf '[{\"number\":9001,\"security_vulnerability\":{\"severity\":\"critical\"}}]';;
  *severity=high*) echo 'gh: HTTP 502 Bad Gateway' >&2; exit 1;;",
        );
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = github_remote_repo();

        let report = load_dependabot_alerts(repo.path().to_str().unwrap());
        assert_eq!(report.partial_tiers, vec!["high".to_string()]);
        assert!(report.error.is_none(), "a partial answer is not an error");
        assert!(report.unavailable_reason.is_none());
        // The tier that failed has no rows, and the newest page stands in.
        assert!(
            report.alerts.len() > 1,
            "the newest page is kept: {}",
            report.alerts.len()
        );
    }

    fn page_row(number: u64) -> Value {
        serde_json::json!({ "number": number })
    }

    /// A full first page, then per-tier answers from `tier`.
    fn tiered_fetch<'a>(
        tier: impl Fn(&str) -> Result<Vec<Value>, CommandError> + Sync + 'a,
    ) -> impl Fn(&str, usize, Duration) -> Result<Vec<Value>, CommandError> + Sync + 'a {
        move |query, _per_page, _timeout| {
            if query.is_empty() {
                Ok((1..=ALERT_PAGE_MAX as u64).map(page_row).collect())
            } else {
                tier(query)
            }
        }
    }

    fn rows_in(fetched: &AlertFetch) -> Vec<Value> {
        serde_json::from_str(&fetched.text).unwrap()
    }

    /// At most `ALERT_TIER_CONCURRENCY` tier requests are in flight, and more
    /// than one is: that is the whole of the speed-up over a sequential loop,
    /// shown here without a wall clock.
    #[test]
    fn tiers_run_up_to_the_concurrency_cap_and_no_further() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let in_flight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let fetch = tiered_fetch(|_| {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(60));
            in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(Vec::new())
        });
        let tiers = [
            "critical", "high", "medium", "low", "note", "warning", "error",
        ];
        let fetched =
            collect_alerts_worst_first(&fetch, &tiers, Instant::now() + Duration::from_secs(30))
                .unwrap();
        assert!(fetched.partial_tiers.is_empty());
        assert_eq!(peak.load(Ordering::SeqCst), ALERT_TIER_CONCURRENCY);
    }

    /// A tier past the deadline is not waited for and not forgotten: it is
    /// named, and none of its requests is made.
    #[test]
    fn tiers_past_the_deadline_are_named_not_requested() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tier_calls = AtomicUsize::new(0);
        let fetch = tiered_fetch(|_| {
            tier_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        });
        let fetched =
            collect_alerts_worst_first(&fetch, &["critical", "high"], Instant::now()).unwrap();
        assert_eq!(tier_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fetched.partial_tiers, vec!["critical", "high"]);
        // Nothing of the tiers was read, so the newest page is what is shown.
        assert_eq!(rows_in(&fetched).len(), ALERT_PAGE_MAX);
    }

    /// Every request is handed the time left, never more than the deadline:
    /// a slow tier cannot hold the fetch past it.
    #[test]
    fn each_request_is_bounded_by_the_time_left_on_the_deadline() {
        let longest = std::sync::Mutex::new(Duration::ZERO);
        let fetch = |query: &str, _per_page: usize, timeout: Duration| {
            let mut longest = longest.lock().unwrap();
            *longest = (*longest).max(timeout);
            if query.is_empty() {
                Ok((1..=ALERT_PAGE_MAX as u64).map(page_row).collect())
            } else {
                Ok(Vec::new())
            }
        };
        let budget = Duration::from_secs(7);
        collect_alerts_worst_first(&fetch, &["critical"], Instant::now() + budget).unwrap();
        let longest = *longest.lock().unwrap();
        assert!(longest <= budget, "a request was allowed {longest:?}");
        assert!(
            longest > Duration::from_secs(5),
            "and not starved: {longest:?}"
        );
    }

    /// A tier that errors loses only itself.
    #[test]
    fn a_tier_error_keeps_the_rows_of_the_tiers_that_answered() {
        let fetch = tiered_fetch(|query| match query {
            "&severity=critical" => Ok(vec![page_row(9001)]),
            "&severity=high" => Err("HTTP 502".into()),
            _ => Ok(Vec::new()),
        });
        let fetched = collect_alerts_worst_first(
            &fetch,
            &["critical", "high", "medium"],
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(fetched.partial_tiers, vec!["high"]);
        let numbers: Vec<u64> = rows_in(&fetched)
            .iter()
            .filter_map(|row| row.get("number").and_then(Value::as_u64))
            .collect();
        assert!(numbers.contains(&9001));
        assert_eq!(
            numbers.len(),
            ALERT_PAGE_MAX + 1,
            "the critical row plus the newest page, each counted once"
        );
    }

    /// Every tier failing is a short, loudly partial list, never an empty one.
    #[test]
    fn all_tiers_failing_is_partial_with_the_newest_page_not_empty() {
        let fetch = tiered_fetch(|_| Err("HTTP 500".into()));
        let fetched = collect_alerts_worst_first(
            &fetch,
            &["critical", "high", "medium", "low"],
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(
            fetched.partial_tiers,
            vec!["critical", "high", "medium", "low"]
        );
        assert_eq!(rows_in(&fetched).len(), ALERT_PAGE_MAX);
    }

    /// A first page that fails is the one failure that fails the fetch: there
    /// is nothing to be partial about.
    #[test]
    fn a_failing_first_page_fails_the_fetch() {
        let fetch = |_: &str, _: usize, _: Duration| -> Result<Vec<Value>, CommandError> {
            Err("HTTP 401".into())
        };
        let error = collect_alerts_worst_first(
            &fetch,
            &["critical"],
            Instant::now() + Duration::from_secs(5),
        )
        .err()
        .unwrap();
        assert_eq!(error, "HTTP 401");
    }

    /// A page that is not full is the whole answer, with no tier requests.
    #[test]
    fn a_short_first_page_asks_for_no_tiers() {
        let fetch = |query: &str, _: usize, _: Duration| -> Result<Vec<Value>, CommandError> {
            assert!(
                query.is_empty(),
                "no tier request for a short page: {query}"
            );
            Ok(vec![page_row(1), page_row(2)])
        };
        let fetched = collect_alerts_worst_first(
            &fetch,
            &["critical"],
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(fetched.partial_tiers.is_empty());
        assert_eq!(rows_in(&fetched).len(), 2);
    }
}

#[cfg(test)]
mod non_ascii_tail_tests {
    use super::*;
    use proptest::prelude::*;

    /// A remote whose last bytes are multi-byte used to put the `len - 4`
    /// slice inside a character and panic before any validation ran.
    #[test]
    fn a_non_ascii_tail_is_refused_without_panicking() {
        for url in [
            "https://github.com/acme/Mülle",
            "git@github.com:acme/Zoë123",
            "https://github.com/acme/日ab",
        ] {
            assert_eq!(parse_github_remote_url(url), None, "{url}");
        }
    }

    #[test]
    fn a_dot_git_suffix_still_trims_in_any_case() {
        for url in [
            "https://github.com/o/r.git",
            "https://github.com/o/r.GIT",
            "git@github.com:o/r.Git",
        ] {
            let parsed = parse_github_remote_url(url).expect(url);
            assert_eq!((parsed.owner.as_str(), parsed.name.as_str()), ("o", "r"));
        }
    }

    #[test]
    fn an_odd_extra_remote_cannot_hide_a_valid_origin() {
        let output = "upstream\thttps://example.com/acme/Mülle (fetch)\n\
                      upstream\thttps://example.com/acme/Mülle (push)\n\
                      origin\thttps://github.com/o/r.git (fetch)\n\
                      origin\thttps://github.com/o/r.git (push)\n";
        let picked = pick_github_remote(output).expect("origin survives");
        assert_eq!((picked.owner.as_str(), picked.name.as_str()), ("o", "r"));
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn arbitrary_text_never_panics_the_remote_parsers(
            tail in any::<String>(),
            head in prop::sample::select(vec![
                "https://github.com/acme/",
                "git@github.com:acme/",
                "ssh://git@github.com/acme/",
                "",
            ]),
        ) {
            let url = format!("{head}{tail}");
            let _ = parse_github_remote_url(&url);
            let _ = pick_github_remote(&format!("origin\t{url} (fetch)\n{tail}"));
        }
    }

    #[test]
    fn parse_issue_view_normalizes_state_and_preserves_fields() {
        let json = br#"{
            "number": 42,
            "title": "Sync queue",
            "body": "Body text\n\n<!-- gitpulse-outbox-idempotency: key-1 -->",
            "state": "OPEN",
            "url": "https://github.com/acme/repo/issues/42",
            "labels": [{"name": "bug"}, {"name": "  "}, {"name": "ui"}],
            "updatedAt": "2026-11-14T00:00:00Z"
        }"#;
        let detail = parse_issue_view(json).expect("issue view parses");
        assert_eq!(detail.number, 42);
        assert_eq!(detail.state, "open");
        assert_eq!(detail.labels, vec!["bug", "ui"]);
        assert_eq!(strip_outbox_marker(&detail.body), "Body text");
        assert!(outbox_marker("key-1").contains("gitpulse-outbox-idempotency: key-1"));
    }

    #[test]
    fn a_body_whose_marker_prefix_and_suffix_share_a_space_is_left_alone_not_a_panic() {
        // Prefix + "-->" ends with the suffix (the prefix's last space is the
        // suffix's first), so the inner range used to run from byte 34 to byte 33.
        let overlapping = format!("{OUTBOX_MARKER_PREFIX}-->");
        assert_eq!(strip_outbox_marker(&overlapping), overlapping);
        // And a marker with nothing inside still strips, as a whole one does.
        let empty = format!("Body\n\n{OUTBOX_MARKER_PREFIX}{OUTBOX_MARKER_SUFFIX}");
        assert_eq!(strip_outbox_marker(&empty), "Body");
        // Multibyte text around a real marker is untouched by the cut.
        let multibyte = format!("é ünï {}", outbox_marker("clé-1"));
        assert_eq!(strip_outbox_marker(&multibyte), "é ünï");
    }

    #[test]
    fn issue_edit_and_state_argv_render_flags_safely() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };
        let args = issue_edit_argv(
            &remote,
            19,
            Some("  Updated  "),
            Some("New body"),
            &["p1".into()],
            &["old".into()],
        );
        assert_eq!(
            args,
            vec![
                "gh",
                "issue",
                "edit",
                "19",
                "--title",
                "Updated",
                "--body",
                "New body",
                "--add-label",
                "p1",
                "--remove-label",
                "old",
                "--repo",
                "acme/repo",
            ]
        );
        assert_eq!(
            issue_state_argv(&remote, 19, "closed").unwrap(),
            vec!["gh", "issue", "close", "19", "--repo", "acme/repo"]
        );
        assert_eq!(
            issue_state_argv(&remote, 19, "open").unwrap(),
            vec!["gh", "issue", "reopen", "19", "--repo", "acme/repo"]
        );
        assert!(issue_state_argv(&remote, 19, "invalid").is_none());
    }

    #[test]
    fn outbox_issue_executors_validate_inputs_before_spawning() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };
        assert_eq!(
            parse_issue_number_from_url("creating...\nhttps://github.com/acme/repo/issues/314\n"),
            Some(314)
        );
        let bad_state = execute_outbox_create_issue(
            "/nonexistent",
            &remote,
            IssueContent {
                title: "Title",
                body: "Body",
                state: "bogus",
                labels: &[],
            },
            "k1",
        );
        assert!(matches!(
            bad_state,
            GhMutationOutcome::DefinitiveFailure {
                retryable: false,
                ..
            }
        ));
        let bad_label = execute_outbox_update_issue(
            "/nonexistent",
            &remote,
            12,
            &["labels".into()],
            IssueContent {
                title: "Title",
                body: "Body",
                state: "open",
                labels: &["-evil".into()],
            },
            None,
        );
        assert!(matches!(
            bad_label,
            GhMutationOutcome::DefinitiveFailure {
                retryable: false,
                ..
            }
        ));
        let timeout_err = CommandError::plain("gh issue create timed out after 90s");
        assert!(matches!(
            classify_gh_mutation_error(&timeout_err),
            GhMutationOutcome::Uncertain { .. }
        ));
        let rate_err = CommandError::plain("HTTP 429 API rate limit exceeded");
        assert!(matches!(
            classify_gh_mutation_error(&rate_err),
            GhMutationOutcome::DefinitiveFailure {
                retryable: true,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn find_issue_by_marker_and_update_use_view_and_edit() {
        use std::os::unix::fs::PermissionsExt;
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let log = fixture.path().join("gh.log");
        let marker = outbox_marker("idem-99");
        let issue_json = serde_json::json!({
            "number": 77,
            "title": "From outbox",
            "body": format!("Details\n\n{marker}"),
            "state": "OPEN",
            "url": "https://github.com/acme/repo/issues/77",
            "labels": [{"name": "bug"}],
            "updatedAt": "2026-11-14T00:00:00Z"
        });
        let issue_list_json = serde_json::json!([issue_json]).to_string();
        let issue_view_json = serde_json::json!({
            "number": 77,
            "title": "Renamed",
            "body": "Updated body",
            "state": "CLOSED",
            "url": "https://github.com/acme/repo/issues/77",
            "labels": [{"name": "ops"}],
            "updatedAt": "2026-11-14T00:05:00Z"
        })
        .to_string();
        let script = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{log}'\n\
             case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac\n\
             case \"$1 $2\" in\n\
               \"issue list\") printf '%s' '{list}'; exit 0;;\n\
               \"issue view\") printf '%s' '{view}'; exit 0;;\n\
               \"issue edit\"|\"issue close\"|\"issue reopen\") exit 0;;\n\
             esac\n\
             exit 1\n",
            log = log.display(),
            list = issue_list_json.replace('\'', "'\\''"),
            view = issue_view_json.replace('\'', "'\\''"),
        );
        let bin = fixture.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = format!("{}:/usr/bin:/bin", bin.display());
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = crate::test_support::git_repo();
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };

        let found = find_issue_by_marker(repo.path().to_str().unwrap(), &remote, "idem-99")
            .unwrap()
            .expect("marker match");
        assert_eq!(found.number, 77);
        assert_eq!(strip_outbox_marker(&found.body), "Details");

        let current = IssueDetail {
            number: 77,
            title: "From outbox".into(),
            body: "Details".into(),
            state: "open".into(),
            url: "https://github.com/acme/repo/issues/77".into(),
            labels: vec!["bug".into()],
            updated_at: "2026-11-14T00:00:00Z".into(),
        };
        let outcome = execute_outbox_update_issue(
            repo.path().to_str().unwrap(),
            &remote,
            77,
            &[
                "title".into(),
                "body".into(),
                "state".into(),
                "labels".into(),
            ],
            IssueContent {
                title: "Renamed",
                body: "Updated body",
                state: "closed",
                labels: &["ops".into()],
            },
            Some(&current),
        );
        match outcome {
            GhMutationOutcome::Applied(updated) => {
                assert_eq!(updated.state, "closed");
                assert_eq!(updated.labels, vec!["ops"]);
            }
            other => panic!("expected Applied outcome, got {other:?}"),
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged
            .lines()
            .any(|l| l.starts_with("issue list --state all --search")));
        assert!(logged.lines().any(|l| l.contains("issue edit 77")
            && l.contains("--add-label ops")
            && l.contains("--remove-label bug")));
        assert!(logged
            .lines()
            .any(|l| l.starts_with("issue close 77 --repo acme/repo")));
    }

    #[test]
    fn parse_pr_diff_bounds_oversized_diffs_on_line_boundaries() {
        assert_eq!(
            pr_diff_leading_args("42"),
            ["pr", "diff", "42", "--color=never"]
        );

        let small = "diff --git a/a.rs b/a.rs\n+hello\n";
        let ok = parse_pr_diff(42, small);
        assert_eq!(ok.number, 42);
        assert!(!ok.truncated);
        assert_eq!(ok.total_bytes, small.len());
        assert_eq!(ok.patch, small);

        let chunk = format!("+{}\n", "é".repeat(500));
        let mut huge = String::new();
        while huge.len() <= MAX_PR_DIFF_BYTES + 1024 {
            huge.push_str(&chunk);
        }
        let capped = parse_pr_diff(99, &huge);
        assert!(capped.truncated);
        assert_eq!(capped.total_bytes, huge.len());
        assert!(capped.patch.len() <= MAX_PR_DIFF_BYTES);
        assert!(capped.patch.ends_with('é'));
    }

    #[test]
    fn parse_pr_files_page_parses_entries_and_pagination_flags() {
        let remote = GitHubRepoRef {
            host: "github.example.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };
        assert_eq!(
            pr_files_endpoint(&remote, 42, 0, 250),
            "repos/acme/repo/pulls/42/files?per_page=100&page=1"
        );
        assert_eq!(
            api_host_flags(&remote),
            vec!["--hostname".to_string(), "github.example.com".to_string()]
        );

        let raw = r#"[
            {
                "filename": "src/new.rs",
                "previous_filename": "src/old.rs",
                "status": "renamed",
                "additions": 10,
                "deletions": 2,
                "changes": 12,
                "patch": "@@ -1,2 +1,3 @@\n-a\n+b\n"
            },
            {
                "filename": "big/generated.json",
                "status": "modified",
                "additions": 5000,
                "deletions": 0,
                "changes": 5000
            }
        ]"#;
        let page = parse_pr_files_page(42, 1, 2, raw).expect("parse page");
        assert_eq!(page.number, 42);
        assert_eq!(page.page, 1);
        assert_eq!(page.per_page, 2);
        assert!(page.has_next_page);
        assert_eq!(page.files.len(), 2);
        assert_eq!(page.files[0].filename, "src/new.rs");
        assert_eq!(
            page.files[0].previous_filename.as_deref(),
            Some("src/old.rs")
        );
        assert!(page.files[0].patch.is_some());
        assert_eq!(page.files[1].filename, "big/generated.json");
        assert!(page.files[1].patch.is_none());

        let last_page = parse_pr_files_page(42, 2, 100, raw).expect("parse last page");
        assert!(!last_page.has_next_page);
    }

    #[test]
    fn extract_file_patch_from_reader_stops_after_target_and_caps_at_limit() {
        let diff = concat!(
            "diff --git a/first.ts b/first.ts\n",
            "--- a/first.ts\n",
            "+++ b/first.ts\n",
            "@@ -1 +1 @@\n",
            "-one\n",
            "+ONE\n",
            "diff --git \"a/dir with b/target.ts\" \"b/dir with b/target.ts\"\n",
            "--- \"a/dir with b/target.ts\"\n",
            "+++ \"b/dir with b/target.ts\"\n",
            "@@ -1 +1,2 @@\n",
            "+alpha\n",
            "+beta\n",
            "diff --git a/third.ts b/third.ts\n",
            "--- a/third.ts\n",
            "+++ b/third.ts\n",
            "@@ -1 +1 @@\n",
            "-three\n",
            "+THREE\n",
        );

        let extracted = extract_file_patch_from_reader(
            std::io::Cursor::new(diff.as_bytes()),
            "dir with b/target.ts",
            MAX_PR_FILE_PATCH_BYTES,
        )
        .expect("read diff")
        .expect("target matched");
        assert!(!extracted.1);
        assert!(extracted.0.contains("+alpha\n+beta\n"));
        assert!(!extracted.0.contains("first.ts"));
        assert!(!extracted.0.contains("third.ts"));

        // Enforce tight byte cap and verify truncation flag.
        let capped = extract_file_patch_from_reader(
            std::io::Cursor::new(diff.as_bytes()),
            "dir with b/target.ts",
            80,
        )
        .expect("read capped")
        .expect("target matched");
        assert!(capped.1);
        assert!(capped.0.len() <= 80);

        // Missing file returns None.
        let missing = extract_file_patch_from_reader(
            std::io::Cursor::new(diff.as_bytes()),
            "nonexistent.ts",
            MAX_PR_FILE_PATCH_BYTES,
        )
        .expect("read missing");
        assert!(missing.is_none());
    }

    #[test]
    fn bound_page_size_and_cursor_validation_enforce_limits() {
        assert_eq!(bound_page_size(None, 50), 50);
        assert_eq!(bound_page_size(Some(0), 50), 1);
        assert_eq!(bound_page_size(Some(25), 50), 25);
        assert_eq!(bound_page_size(Some(999), 50), MAX_PAGE_SIZE);

        assert_eq!(
            validate_pagination_cursor(" Y3Vyc29yOjE= ").unwrap(),
            "Y3Vyc29yOjE="
        );
        assert!(validate_pagination_cursor("").is_err());
        assert!(validate_pagination_cursor("bad\ncursor").is_err());
    }

    #[test]
    fn parse_link_next_cursor_extracts_after_and_page_params() {
        let after_link = r#"<https://api.github.com/repositories/1/dependabot/alerts?state=open&per_page=50&after=Y3Vyc29yOjUw>; rel="next", <https://api.github.com/repositories/1/dependabot/alerts?state=open&per_page=50&before=abc>; rel="prev""#;
        assert_eq!(
            parse_link_next_cursor(after_link).as_deref(),
            Some("Y3Vyc29yOjUw")
        );

        let page_link = r#"<https://api.github.com/repositories/1/code-scanning/alerts?state=open&per_page=50&page=2>; rel="next", <https://api.github.com/repositories/1/code-scanning/alerts?state=open&per_page=50&page=4>; rel="last""#;
        assert_eq!(parse_link_next_cursor(page_link).as_deref(), Some("2"));

        let no_next =
            r#"<https://api.github.com/repositories/1/dependabot/alerts?before=abc>; rel="prev""#;
        assert_eq!(parse_link_next_cursor(no_next), None);
    }

    #[test]
    fn split_http_headers_and_body_handles_status_and_crlf() {
        let raw = "HTTP/2.0 200 OK\r\nContent-Type: application/json\r\nLink: <https://api.github.com/x?after=cur2>; rel=\"next\"\r\n\r\n[{\"number\":1}]";
        let (headers, body) = split_http_headers_and_body(raw);
        assert_eq!(body, "[{\"number\":1}]");
        assert_eq!(
            headers
                .get("link")
                .and_then(|v| parse_link_next_cursor(v))
                .as_deref(),
            Some("cur2")
        );
    }

    #[test]
    fn parse_graphql_prs_issues_releases_extracts_totals_and_cursors() {
        let pr_conn: Value = serde_json::from_str(
            r#"{
                "totalCount": 137,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjUw" },
                "nodes": [{
                    "number": 42,
                    "title": "Add cursor pagination",
                    "state": "OPEN",
                    "headRefName": "feat/cursor",
                    "baseRefName": "main",
                    "url": "https://github.com/acme/app/pull/42",
                    "isDraft": false,
                    "createdAt": "2026-04-01T00:00:00Z",
                    "updatedAt": "2026-04-02T00:00:00Z",
                    "reviewDecision": "APPROVED",
                    "isCrossRepository": false,
                    "headRepositoryOwner": { "login": "acme" },
                    "reviews": { "nodes": [{ "submittedAt": "2026-04-01T02:00:00Z", "state": "APPROVED" }] },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                }]
            }"#,
        )
        .unwrap();
        let pr_slice = parse_graphql_prs_connection(&pr_conn).unwrap();
        assert_eq!(pr_slice.total_count, Some(137));
        assert!(pr_slice.has_more);
        assert_eq!(pr_slice.next_cursor.as_deref(), Some("Y3Vyc29yOjUw"));
        assert_eq!(pr_slice.items.len(), 1);
        assert_eq!(pr_slice.items[0].number, 42);
        assert_eq!(pr_slice.items[0].ci_status, "success");
        assert_eq!(pr_slice.items[0].first_review_at, "2026-04-01T02:00:00Z");

        let issue_conn: Value = serde_json::from_str(
            r#"{
                "totalCount": 88,
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                    "number": 9,
                    "title": "Pagination UX",
                    "state": "OPEN",
                    "url": "https://github.com/acme/app/issues/9",
                    "updatedAt": "2026-04-02T01:00:00Z",
                    "author": { "login": "ada" },
                    "labels": { "nodes": [{ "name": "enhancement" }] }
                }]
            }"#,
        )
        .unwrap();
        let issue_slice = parse_graphql_issues_connection(&issue_conn).unwrap();
        assert_eq!(issue_slice.total_count, Some(88));
        assert!(!issue_slice.has_more);
        assert_eq!(issue_slice.next_cursor, None);
        assert_eq!(issue_slice.items[0].labels, vec!["enhancement"]);

        let release_conn: Value = serde_json::from_str(
            r#"{
                "totalCount": 14,
                "pageInfo": { "hasNextPage": true, "endCursor": "rel-cur-2" },
                "nodes": [{
                    "tagName": "v2.0.0",
                    "name": "v2.0.0",
                    "isDraft": false,
                    "isPrerelease": false,
                    "isLatest": true,
                    "publishedAt": "2026-04-01T00:00:00Z",
                    "url": "https://github.com/acme/app/releases/tag/v2.0.0"
                }]
            }"#,
        )
        .unwrap();
        let rel_slice =
            parse_graphql_releases_connection(&release_conn, "https://github.com/acme/app")
                .unwrap();
        assert_eq!(rel_slice.total_count, Some(14));
        assert!(rel_slice.has_more);
        assert_eq!(rel_slice.next_cursor.as_deref(), Some("rel-cur-2"));
        assert!(rel_slice.items[0].is_latest);
    }

    #[test]
    fn parse_workflow_runs_rest_extracts_total_count_and_next_page_cursor() {
        let json = r#"{
            "total_count": 45,
            "workflow_runs": [{
                "id": 1001,
                "name": "CI",
                "display_title": "feat: pagination",
                "status": "completed",
                "conclusion": "success",
                "head_branch": "main",
                "html_url": "https://github.com/acme/app/actions/runs/1001",
                "created_at": "2026-04-01T00:00:00Z",
                "run_started_at": "2026-04-01T00:00:10Z",
                "updated_at": "2026-04-01T00:02:00Z",
                "head_sha": "abc123",
                "event": "push"
            }]
        }"#;
        let page1 = parse_workflow_runs_rest(json.as_bytes(), 1, 20).unwrap();
        assert_eq!(page1.total_count, Some(45));
        assert!(page1.has_more);
        assert_eq!(page1.next_cursor.as_deref(), Some("2"));
        assert_eq!(page1.items.len(), 1);
        assert_eq!(page1.items[0].id, 1001);

        let page3 = parse_workflow_runs_rest(json.as_bytes(), 3, 20).unwrap();
        assert_eq!(page3.total_count, Some(45));
        assert!(!page3.has_more);
        assert_eq!(page3.next_cursor, None);
    }

    #[test]
    fn graphql_args_pass_raw_string_variables_via_f_flag() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "app".into(),
        };
        let args = gh_graphql_args_with_vars(
            &remote,
            "query { viewer { login } }",
            &[("cursor", "Y3Vyc29yOjE=")],
        );
        assert!(args.windows(2).any(|w| w == ["-f", "owner=acme"]));
        assert!(args.windows(2).any(|w| w == ["-f", "name=app"]));
        assert!(args.windows(2).any(|w| w == ["-f", "cursor=Y3Vyc29yOjE="]));
        assert!(!args.iter().any(|a| a == "-F"));
    }

    #[test]
    fn parse_github_repo_list_handles_valid_json_and_null_description() {
        let payload = br#"[
            {
                "nameWithOwner": "acme/widget",
                "description": "Core widget library",
                "url": "https://github.com/acme/widget",
                "sshUrl": "git@github.com:acme/widget.git",
                "isPrivate": false,
                "updatedAt": "2026-11-14T12:00:00Z"
            },
            {
                "nameWithOwner": "acme/secret",
                "description": null,
                "url": "https://github.com/acme/secret",
                "sshUrl": "git@github.com:acme/secret.git",
                "isPrivate": true,
                "updatedAt": "2026-11-15T08:30:00Z"
            }
        ]"#;
        let repos = parse_github_repo_list(payload).expect("valid repo list JSON");
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].name_with_owner, "acme/widget");
        assert_eq!(repos[0].description, "Core widget library");
        assert_eq!(repos[0].url, "https://github.com/acme/widget");
        assert_eq!(repos[0].ssh_url, "git@github.com:acme/widget.git");
        assert!(!repos[0].is_private);
        assert_eq!(repos[0].updated_at, "2026-11-14T12:00:00Z");

        assert_eq!(repos[1].name_with_owner, "acme/secret");
        assert_eq!(repos[1].description, "");
        assert!(repos[1].is_private);

        assert!(parse_github_repo_list(b"{not-json").is_err());
    }

    #[test]
    fn list_github_repos_with_reports_cli_fallback_and_command_errors() {
        let not_found = list_github_repos_with(&ToolProbe::NotFound("gh".into()), |_, _| {
            panic!("should not spawn gh when missing");
        });
        assert!(!not_found.cli_present);
        assert!(not_found.repos.is_empty());
        assert_eq!(not_found.error.as_deref(), Some(GH_NOT_INSTALLED));

        let failed_probe = list_github_repos_with(
            &ToolProbe::FoundButFailed("permission denied".into()),
            |_, _| panic!("should not spawn gh when probe failed"),
        );
        assert!(failed_probe.cli_present);
        assert!(failed_probe.repos.is_empty());
        assert!(failed_probe
            .error
            .as_deref()
            .unwrap_or("")
            .contains("permission denied"));

        let unauth = list_github_repos_with(
            &ToolProbe::Present("gh version 2.60.0".into()),
            |args, _| {
                assert_eq!(args[0], "repo");
                assert_eq!(args[1], "list");
                assert_eq!(args[2], "--limit");
                assert_eq!(args[3], "100");
                Ok(CapturedOutput {
                    success: false,
                    status_code: 4,
                    stdout: Vec::new(),
                    stderr: b"To get started with GitHub CLI, please run:  gh auth login\n"
                        .to_vec(),
                })
            },
        );
        assert!(unauth.cli_present);
        assert!(unauth.repos.is_empty());
        assert!(unauth
            .error
            .as_deref()
            .unwrap_or("")
            .contains("gh auth login"));

        let ok = list_github_repos_with(&ToolProbe::Present("gh version 2.60.0".into()), |_, _| {
            Ok(CapturedOutput {
                success: true,
                status_code: 0,
                stdout: br#"[{"nameWithOwner":"acme/app","description":"App","url":"https://github.com/acme/app","sshUrl":"git@github.com:acme/app.git","isPrivate":false,"updatedAt":"2026-12-01T00:00:00Z"}]"#.to_vec(),
                stderr: Vec::new(),
            })
        });
        assert!(ok.cli_present);
        assert!(ok.error.is_none());
        assert_eq!(ok.repos.len(), 1);
        assert_eq!(ok.repos[0].name_with_owner, "acme/app");
    }

    #[test]
    fn parse_pr_view_extracts_commits_and_commit_diff_endpoint_validates_sha() {
        let json = serde_json::json!({
            "number": 12,
            "title": "Split review",
            "state": "OPEN",
            "url": "https://github.com/acme/gitpulse/pull/12",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "feat/split",
            "baseRefName": "main",
            "headRefOid": "a".repeat(40),
            "body": "",
            "additions": 10,
            "deletions": 2,
            "changedFiles": 2,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": null,
            "statusCheckRollup": [],
            "commits": [
                {
                    "oid": "1234567890abcdef1234567890abcdef12345678",
                    "messageHeadline": "Add split view",
                    "committedDate": "2026-12-01T10:00:00Z",
                    "authors": [{"login": "ada", "name": "Ada Lovelace"}]
                },
                {
                    "oid": "abcdef1234567",
                    "messageHeadline": "Add tests",
                    "committedDate": "2026-12-01T11:00:00Z",
                    "authors": [{"login": "", "name": "Grace Hopper"}]
                }
            ]
        });
        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert_eq!(detail.commits.len(), 2);
        assert_eq!(
            detail.commits[0].oid,
            "1234567890abcdef1234567890abcdef12345678"
        );
        assert_eq!(detail.commits[0].message_headline, "Add split view");
        assert_eq!(detail.commits[0].author, "ada");
        assert_eq!(detail.commits[1].author, "Grace Hopper");

        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        assert_eq!(
            pr_commit_diff_endpoint(&remote, "1234567890abcdef").unwrap(),
            "repos/acme/gitpulse/commits/1234567890abcdef"
        );
        assert!(pr_commit_diff_endpoint(&remote, "short").is_err());
        assert!(pr_commit_diff_endpoint(&remote, "../etc/passwd").is_err());
        assert!(pr_commit_diff_endpoint(&remote, "zzzzzzzz").is_err());
    }
}
