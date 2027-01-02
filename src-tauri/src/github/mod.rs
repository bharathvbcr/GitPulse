// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::analyzer::deps::severity_rank;
use crate::engine::git_cli::{git_text, validate_repo, validate_repo_git_safe};
use crate::engine::process::{
    capture_command, capture_command_with_stdin, classify_tool_probe, run_command_in,
    CapturedOutput, RunError, ToolProbe,
};
use crate::harness::{PolicyStatus, PolicyVerdict};
use crate::ipc_error::CommandError;
pub mod actions;
pub mod ast_dedup;
pub mod avatars;
pub mod ci_watch_playbook;
pub mod forge;
pub mod inbox_sync;
#[cfg(feature = "gui")]
pub mod manvi_review;
pub mod orchestrate;
pub mod outcome;
pub mod pr_coordinator;
pub mod pr_order;
pub mod pr_preflight;
pub mod pr_worktree;
mod remote_choice;
pub(crate) mod ssh_alias;
pub use pr_coordinator::{
    fetch_check_run_logs_cached, CheckLogStep, CheckRunLogsReport, FailedCheckStep, PrCoordinator,
    PrCreateGate, PrGatePolicy,
};
/// Used by the crash report's commands, which only the app registers.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) mod upstream;
use outcome::RunOutcome;
pub use remote_choice::GitHubRemoteOption;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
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
    /// Head commit OID as reported by `gh pr list --json headRefOid`; empty when unavailable.
    #[serde(default)]
    pub head_oid: String,
    /// Login of the author; empty when gh did not report one (a deleted account).
    #[serde(default)]
    pub author: String,
    /// Diff size as GitHub counts it. All three are absent, never zero, from a
    /// forge whose listing does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<u64>,
    /// Logins of the accounts it is assigned to.
    #[serde(default)]
    pub assignees: Vec<String>,
    /// Label names attached to the pull request.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Counts of individual checks derived from `statusCheckRollup`.
    #[serde(default)]
    pub checks_passed: u32,
    #[serde(default)]
    pub checks_failed: u32,
    #[serde(default)]
    pub checks_pending: u32,
    #[serde(default)]
    pub checks_total: u32,
    /// The head has more checks than were read, so the counts are of the first
    /// ones only; `ci_status` takes the rest into account.
    #[serde(default)]
    pub checks_truncated: bool,
}

/// Pull request state filter accepted by paginated listings across GitHub,
/// GitLab, and Bitbucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    Open,
    Closed,
    Merged,
    All,
}

impl PrState {
    /// GraphQL `PullRequestState` enum literal for GitHub.
    pub(crate) fn github_graphql_state(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Closed => "CLOSED",
            Self::Merged => "MERGED",
            Self::All => "OPEN, CLOSED, MERGED",
        }
    }

    /// `gh pr list --state` value.
    fn gh_state(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
            Self::All => "all",
        }
    }
}

/// One cursor-addressed page of pull requests returned by `cmd_github_pr_page`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestPage {
    pub pull_requests: Vec<PullRequestInfo>,
    pub has_next_page: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<u64>,
    pub state: PrState,
}

/// Pull requests GitHub found for a search (`cmd_github_pr_search`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestSearch {
    pub pull_requests: Vec<PullRequestInfo>,
    /// More matched than were read, so the list must not read as complete.
    pub truncated: bool,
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
    /// Logins of the accounts it is assigned to.
    #[serde(default)]
    pub assignees: Vec<String>,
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

/// One issue's own text, read when the issue is added to the task board. The
/// listing leaves it out, so a poll never carries fifty bodies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueTextInfo {
    pub number: u64,
    /// Written by whoever filed the issue: untrusted, and cleaned of hidden and
    /// control characters only.
    pub body: String,
    /// True when `body` was cut at [`PR_BODY_DISPLAY_BYTES`].
    pub body_truncated: bool,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubContext {
    pub available: bool,
    pub cli_present: bool,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    /// The Git remote the repository was found on (`origin`); empty when none
    /// was. A branch of another remote belongs to another repository.
    #[serde(default)]
    pub remote_name: String,
    /// Login `gh` is signed in as on this host, to tell which `assignees` are
    /// the reader. None when it could not be read (an app token has no user),
    /// which means "unknown", never "nothing is assigned to you".
    #[serde(default)]
    pub viewer_login: Option<String>,
    pub pull_requests: Vec<PullRequestInfo>,
    /// True when more open pull requests exist than the first page returned.
    #[serde(default)]
    pub prs_truncated: bool,
    /// Opaque cursor to request the next page of open pull requests, when
    /// `prs_truncated` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prs_end_cursor: Option<String>,
    /// Total number of open pull requests reported by the forge, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prs_total_count: Option<u64>,
    /// Set when the pull-request listing could not run or be parsed, while the
    /// rest of the context is still usable. An empty `pull_requests` with this
    /// set is "could not check", not "no open pull requests".
    #[serde(default)]
    pub prs_error: Option<String>,
    pub issues: Vec<IssueInfo>,
    pub issues_truncated: bool,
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
    pub releases: Vec<ReleaseInfo>,
    #[serde(default)]
    pub releases_truncated: bool,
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
    /// The GitHub remotes to choose from. Absent unless the checkout has
    /// remotes for more than one GitHub repository.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<GitHubRemoteOption>,
    /// Which Git hosting forge this context belongs to (`git_hub`, `git_lab`, `bitbucket`).
    #[serde(default = "default_forge_kind_github")]
    pub forge_kind: forge::ForgeKind,
    /// Lifecycle operations supported by the active forge provider.
    #[serde(default = "forge::ForgeCapabilities::github")]
    pub capabilities: forge::ForgeCapabilities,
}

fn default_forge_kind_github() -> forge::ForgeKind {
    forge::ForgeKind::GitHub
}

/// Just the workflow-run listing, for the live poll.
///
/// [`GitHubContext`] answers the same question, but it costs four `gh` round
/// trips (issues, releases, pull requests, runs) at up to 45s each, and a short
/// one for the signed-in login. A poll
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
    pub owner: String,
    pub repo: String,
    pub runs: Vec<WorkflowRunInfo>,
    pub truncated: bool,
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
            owner: remote.map(|r| r.owner.clone()).unwrap_or_default(),
            repo: remote.map(|r| r.name.clone()).unwrap_or_default(),
            runs: Vec::new(),
            truncated: false,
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
    let (mut report, requested_at) = fetch_workflow_runs_report(repo_path);
    report.went_red = outcome::went_red(&report, requested_at);
    report
}

/// The same listing for the CI watcher. It folds a checked listing into the
/// shared baseline too, but leaves the panel's baseline alone and returns an
/// empty `went_red`: the watcher takes its news from the observer's queue.
pub fn watch_workflow_runs_report(repo_path: &str) -> GitHubRunsReport {
    let (report, requested_at) = fetch_workflow_runs_report(repo_path);
    outcome::observe_report(&report, requested_at);
    report
}

/// One listing, not yet folded into any baseline, and when it was asked for.
fn fetch_workflow_runs_report(repo_path: &str) -> (GitHubRunsReport, Instant) {
    // Stamped before the request, so a slow call that lands after a newer one
    // cannot move the baseline backwards (see `outcome::Observer::observe`).
    let requested_at = Instant::now();
    let report = request_workflow_runs_report(repo_path);
    (report, requested_at)
}

fn request_workflow_runs_report(repo_path: &str) -> GitHubRunsReport {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(remote)) => remote,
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
    match list_workflow_runs(&remote) {
        Ok((runs, truncated)) => GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            runs,
            truncated,
            error: None,
            went_red: Vec::new(),
        },
        Err(error) => GitHubRunsReport::unavailable(true, Some(&remote), error.into_message()),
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

/// Parses an explicit `owner/repo` slug (for example `github.repository` from
/// GitHub Actions) into a [`GitHubRepoRef`] targeting `github.com`, without
/// inspecting any local Git repository or `.git/config`.
///
/// Reuses [`is_valid_repo_component`] so crafted slugs cannot inject CLI flags,
/// path-traversal segments (`..`), or malformed REST endpoints into `gh api`.
pub fn parse_github_repo_slug(slug: &str) -> Result<GitHubRepoRef, CommandError> {
    let trimmed = slug.trim();
    let mut parts = trimmed.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!("invalid --repo-slug {slug:?} (expected owner/repo)").into());
    };
    if !is_valid_repo_component(owner) || !is_valid_repo_component(name) {
        return Err(format!("invalid --repo-slug {slug:?} (expected owner/repo)").into());
    }
    Ok(GitHubRepoRef {
        host: "github.com".to_string(),
        owner: owner.to_string(),
        name: name.to_string(),
    })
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

/// True for hosts GitHub actually serves: `github.com`, any subdomain of it,
/// and GitHub Enterprise Cloud's `*.ghe.com` — case-insensitively.
///
/// This is deliberately suffix-based rather than substring-based: a remote on
/// `notgithub.com` or `github.com.evil.io` must not pass as GitHub, or
/// attacker-chosen remotes would be trusted downstream (`gh` flags, URL
/// building). Self-hosted GHES installs on arbitrary domains are therefore no
/// longer recognized; that trade keeps lookalikes out.
pub fn is_github_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "github.com" || h.ends_with(".github.com") || h.ends_with(".ghe.com")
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

/// Selects the trusted GitHub remote from `git remote -v` output, keeping
/// the git remote name beside the parsed repository.
///
/// Only **fetch** URLs are eligible. `remote -v` lists every remote twice —
/// a fetch line and a push line, told apart by the trailing `(fetch)` /
/// `(push)` marker — and the push URL is whatever the user (or a crafted
/// `.git/config`) pointed it at: trusting it would aim every gh call
/// (`--repo`, Dependabot endpoints, checkout, issue creation) at a
/// repository the user never pulls from. Origin wins over other remotes;
/// among the rest, the first listed fetch URL is used.
///
/// An SSH remote is judged by the host its alias names in the person's own ssh
/// configuration (`git@github-work:o/r` with `HostName github.com`).
pub fn pick_named_github_remote(remote_v_output: &str) -> Option<NamedGitHubRemote> {
    pick_named_github_remote_with(remote_v_output, &ssh_alias::resolve_ssh_host)
}

/// The GitHub repository a fetch URL names, once an SSH host alias is followed
/// through `resolve`. A host the alias lookup cannot place is judged as written.
fn trusted_github_remote(
    url: &str,
    resolve: &dyn Fn(&str) -> Option<String>,
) -> Option<GitHubRepoRef> {
    let mut parsed = parse_github_remote_url(url)?;
    if ssh_alias::is_ssh_remote_url(url) && !ssh_alias::is_hosted_forge(&parsed.host) {
        if let Some(host) = resolve(&parsed.host) {
            // A recognized host keeps its name unless the alias says it is
            // github.com itself (`Host work.github.com`).
            if ssh_alias::is_hosted_forge(&host) || !is_github_host(&parsed.host) {
                parsed.host = host;
            }
        }
    }
    is_github_host(&parsed.host).then_some(parsed)
}

fn pick_named_github_remote_with(
    remote_v_output: &str,
    resolve: &dyn Fn(&str) -> Option<String>,
) -> Option<NamedGitHubRemote> {
    let mut origin: Option<NamedGitHubRemote> = None;
    let mut first: Option<NamedGitHubRemote> = None;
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
        if let Some(github) = trusted_github_remote(url, resolve) {
            let named = NamedGitHubRemote {
                name: name.to_string(),
                github,
            };
            if name == "origin" {
                origin = Some(named);
                break;
            }
            if first.is_none() {
                first = Some(named);
            }
        }
    }
    origin.or(first)
}

/// Selects the trusted GitHub remote from `git remote -v` output.
///
/// See [`pick_named_github_remote`] for which line wins. Callers that also
/// fetch use the named form so the remote name, not the raw URL, is what git
/// receives.
pub fn pick_github_remote(remote_v_output: &str) -> Option<GitHubRepoRef> {
    pick_named_github_remote(remote_v_output).map(|named| named.github)
}

pub fn discover_github_remote(repo_path: &str) -> Result<Option<GitHubRepoRef>, CommandError> {
    Ok(discover_named_github_remote(repo_path)?.map(|named| named.github))
}

/// The repository a pull-request action goes to: the one this checkout's GitHub
/// features use now, and only when it is the one the person was shown. `shown`
/// is the [`gh_repo_flag_value`] the page was read from.
pub fn shown_github_remote(repo_path: &str, shown: &str) -> Result<GitHubRepoRef, CommandError> {
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let shown = shown.trim();
    let now = gh_repo_flag_value(&remote);
    if shown.is_empty() {
        return Err("Waylode doesn't know which repository this page was showing, so nothing was sent to GitHub. Refresh and try again.".into());
    }
    if !now.eq_ignore_ascii_case(shown) {
        return Err(format!("This page shows {shown}, but this checkout's GitHub repository is now {now}, so nothing was sent. Refresh to see {now}, or choose {shown} as the GitHub repository again.").into());
    }
    Ok(remote)
}

/// What a page names beside a button that writes to GitHub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubWriteTarget {
    /// The repository written to, as [`gh_repo_flag_value`] names it. The
    /// action passes it back to [`shown_github_remote`].
    pub repository: String,
    /// `origin` points somewhere else, so the page says where this goes.
    pub apart_from_origin: bool,
}

/// [`GitHubWriteTarget`] for a checkout.
pub fn github_write_target(repo_path: &str) -> Result<GitHubWriteTarget, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (remote_v, choice) = remote_choice::read(&repo)?;
    let remote = remote_choice::pick(&remote_v, &choice)
        .ok_or_else(|| "No GitHub remote configured".to_string())?
        .github;
    Ok(GitHubWriteTarget {
        repository: gh_repo_flag_value(&remote),
        apart_from_origin: remote_choice::origin_apart(
            &remote_v,
            &remote,
            &ssh_alias::resolve_ssh_host,
        )
        .is_some(),
    })
}

/// Where an unattended write (an agent's tool, a merge plan) goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattendedTarget {
    pub remote: GitHubRepoRef,
    /// The repository GitHub features read pull requests from.
    pub default: String,
}

impl UnattendedTarget {
    /// Whether the write goes to the repository pull requests are read from.
    pub fn is_default(&self) -> bool {
        gh_repo_flag_value(&self.remote).eq_ignore_ascii_case(&self.default)
    }

    /// The Git remote whose base branch a pull request opened here is checked
    /// against; `None` for the default repository's. The only other repository
    /// there is to write to is `origin`'s.
    pub fn base_remote(&self) -> Option<&'static str> {
        (!self.is_default()).then_some("origin")
    }

    /// Refuses a merge anywhere but where its checks are read: the preflight
    /// and the review gate read the default repository.
    pub fn require_default_for_merge(self) -> Result<GitHubRepoRef, CommandError> {
        if self.is_default() {
            return Ok(self.remote);
        }
        let named = gh_repo_flag_value(&self.remote);
        Err(format!(
            "Nothing was sent: Waylode checks a pull request in {}, the default repository, before merging, so it cannot merge one in {named}. Run `gh repo set-default {named}` first, or merge it with gh.",
            self.default
        )
        .into())
    }
}

/// [`remote_choice::write_target`] for a checkout.
pub fn unattended_write_target(
    repo_path: &str,
    named: Option<&str>,
) -> Result<UnattendedTarget, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (remote_v, choice) = remote_choice::read(&repo)?;
    let (remote, _) =
        remote_choice::write_target(&remote_v, &choice, named, &ssh_alias::resolve_ssh_host)?;
    let default = remote_choice::pick(&remote_v, &choice)
        .map(|picked| gh_repo_flag_value(&picked.github))
        .unwrap_or_default();
    Ok(UnattendedTarget { remote, default })
}

/// [`discover_github_remote`], with the Git remote's own name.
pub fn discover_named_github_remote(
    repo_path: &str,
) -> Result<Option<NamedGitHubRemote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    find_named_github_remote(&repo)
}

/// The GitHub remote every feature works with: the one chosen with
/// `gh repo set-default`, else the default of [`pick_named_github_remote`].
/// `repo` is already validated.
pub(crate) fn find_named_github_remote(
    repo: &Path,
) -> Result<Option<NamedGitHubRemote>, CommandError> {
    let (remote_v, choice) = remote_choice::read(repo)?;
    Ok(remote_choice::pick(&remote_v, &choice))
}

/// The GitHub remotes a person can choose between; empty when there is nothing
/// to choose.
pub fn github_remote_options(repo_path: &str) -> Result<Vec<GitHubRemoteOption>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (remote_v, choice) = remote_choice::read(&repo)?;
    if !remote_choice::has_a_choice(&remote_v) {
        return Ok(Vec::new());
    }
    Ok(remote_choice::options(
        &remote_v,
        &choice,
        &ssh_alias::resolve_ssh_host,
    ))
}

/// The remote of this checkout that points at `slug` (`owner/repo`): what a
/// record linked to one repository needs, whichever remote is chosen.
#[cfg(feature = "github-sync")]
pub(crate) fn github_remote_by_slug(
    repo_path: &str,
    slug: &str,
) -> Result<Option<GitHubRepoRef>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    Ok(remote_choice::by_slug(
        &remote_v,
        slug,
        &ssh_alias::resolve_ssh_host,
    ))
}

/// The line that makes the remote called `name` the one GitHub features use:
/// gh's own setting, so gh in a terminal agrees.
pub fn set_default_remote_argv(repo_path: &str, name: &str) -> Result<Vec<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    let github = remote_choice::by_name(&remote_v, name, &ssh_alias::resolve_ssh_host)
        .ok_or_else(|| format!("{name:?} is not a GitHub remote of this repository"))?;
    Ok(default_repo_argv(&github))
}

fn default_repo_argv(github: &GitHubRepoRef) -> Vec<String> {
    vec![
        "gh".to_string(),
        "repo".to_string(),
        "set-default".to_string(),
        gh_repo_flag_value(github),
    ]
}

/// Runs the line [`set_default_remote_argv`] built.
pub fn set_default_remote(repo_path: &str, argv: &[String]) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("gh", &refs, Duration::from_secs(60), Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// The `--head` of a pull request from `branch` into `base`: `owner:branch`
/// when the branch is pushed to another owner's repository, as in a fork
/// checkout whose chosen remote is the parent.
pub fn pull_request_head(
    repo_path: &str,
    base: &GitHubRepoRef,
    branch: &str,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    let head_on = |push_remote: &str| {
        remote_choice::pull_request_head(
            &remote_v,
            base,
            branch,
            push_remote,
            &ssh_alias::resolve_ssh_host,
        )
        .map_err(CommandError::from)
    };
    if !remote_choice::has_a_choice(&remote_v) {
        return head_on(remote_choice::first_name(&remote_v));
    }
    let refname = format!("refs/heads/{branch}");
    let push_remote = git_text(
        &repo,
        &["for-each-ref", "--format=%(push:remotename)", &refname],
    )?;
    let mut push_remote = push_remote.trim();
    if !push_remote.is_empty() && push_remote != "origin" {
        // A branch started from `upstream/main` has the parent as its remote
        // and may have been pushed to the fork: where the branch was last seen
        // decides then.
        let configured = format!("refs/remotes/{push_remote}/{branch}");
        let origin = format!("refs/remotes/origin/{branch}");
        let seen = git_text(
            &repo,
            &["for-each-ref", "--format=%(refname)", &configured, &origin],
        )?;
        let has = |wanted: &str| seen.lines().any(|line| line.trim() == wanted);
        if has(&origin) && !has(&configured) {
            push_remote = "origin";
        }
    }
    head_on(push_remote)
}

/// [`pull_request_head`] of a branch that is pushed to the remote `pushed_to`.
fn published_head(
    repo_path: &str,
    base: &GitHubRepoRef,
    branch: &str,
    pushed_to: &str,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    crate::engine::remotes::require_configured(&repo, pushed_to)?;
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    remote_choice::published_head(
        &remote_v,
        base,
        branch,
        pushed_to,
        &ssh_alias::resolve_ssh_host,
    )
    .map_err(CommandError::from)
}

/// Refuses `base` as the base of a pull request in `repository` when it is in
/// another repository: GitHub would refuse the pull request, after the stack's
/// branches are pushed. `pushed_to` is the remote `base` is pushed to in the same
/// go. Without it `base` is refused only when it was seen on another remote and
/// on none of `repository`'s. A remote that fetches from `repository` and pushes
/// to another one counts as `repository`'s: where a branch seen there is cannot be
/// told apart without asking GitHub.
pub fn check_stack_base(
    repo_path: &str,
    repository: &GitHubRepoRef,
    base: &str,
    pushed_to: Option<&str>,
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    crate::engine::git_writer::validate_ref_name(base)
        .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    let resolve = &ssh_alias::resolve_ssh_host;
    let seen_on = match pushed_to {
        Some(remote) => {
            crate::engine::remotes::require_configured(&repo, remote)?;
            remote.to_string()
        }
        None => {
            let tracked = |remote: &str| format!("refs/remotes/{remote}/{base}");
            let remotes = remote_choice::remotes_at(&remote_v, repository, resolve);
            let refs: Vec<String> = remotes.iter().map(|(name, _)| tracked(name)).collect();
            // Without a pattern, git would list every ref there is.
            if refs.is_empty() {
                return Ok(());
            }
            let mut args = vec!["for-each-ref", "--format=%(refname)"];
            args.extend(refs.iter().map(String::as_str));
            let seen = git_text(&repo, &args)?;
            let mut on = remotes
                .iter()
                .filter(|(name, _)| seen.lines().any(|line| line.trim() == tracked(name)));
            // Seen nowhere, it is not known to be anywhere else.
            let Some((first, _)) = on.clone().next() else {
                return Ok(());
            };
            if on.any(|(_, there)| *there) {
                return Ok(());
            }
            first.to_string()
        }
    };
    remote_choice::pushed_base(&remote_v, repository, base, &seen_on, resolve)
        .map_err(CommandError::from)
}

/// A [`PrAction::Create`] ready to send, and the local branch it opens from:
/// the one the action names, or the checked-out one. The `--head` in the action
/// is that branch as GitHub finds it: on the remote the action says it is pushed
/// to, else where git's configuration has it ([`pull_request_head`]).
pub fn resolve_create_head(
    repo_path: &str,
    remote: &GitHubRepoRef,
    action: &PrAction,
) -> Result<(PrAction, String), CommandError> {
    let mut named = action.clone();
    let PrAction::Create {
        head, head_remote, ..
    } = &mut named
    else {
        return Err("Only a new pull request has a head branch to choose".into());
    };
    let chosen = head
        .as_deref()
        .map(str::trim)
        .filter(|branch| !branch.is_empty());
    let branch = match chosen {
        Some(branch) => branch.to_string(),
        None => crate::engine::git_reader::GitReader::current_branch(repo_path)?
            .ok_or("A pull request is opened from a branch; HEAD is detached")?,
    };
    crate::engine::git_writer::validate_ref_name(&branch)
        .map_err(|e| e.wrap(|e| format!("Head branch: {e}")))?;
    *head = Some(match head_remote.as_deref() {
        Some(pushed_to) => published_head(repo_path, remote, &branch, pushed_to)?,
        None => pull_request_head(repo_path, remote, &branch)?,
    });
    Ok((named, branch))
}

/// Read-only variant of [`discover_github_remote`] that accepts inert
/// repositories (such as fresh CI checkouts) because it only runs `git remote -v`
/// and a `git config` read, and for an SSH host alias `ssh -G` with the person's
/// own configuration.
pub fn discover_github_remote_git_safe(
    repo_path: &str,
) -> Result<Option<GitHubRepoRef>, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    Ok(find_named_github_remote(&repo)?.map(|named| named.github))
}

#[derive(Debug, Deserialize)]
struct GhPullRequest {
    number: u64,
    title: String,
    state: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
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
    #[serde(default)]
    author: Option<GhAuthor>,
    #[serde(default)]
    additions: Option<u64>,
    #[serde(default)]
    deletions: Option<u64>,
    #[serde(rename = "changedFiles", default)]
    changed_files: Option<u64>,
    #[serde(default)]
    assignees: Option<Vec<GhOwner>>,
    #[serde(default)]
    labels: Option<Vec<GhLabel>>,
}

#[derive(Debug, Deserialize)]
struct GhOwner {
    #[serde(default)]
    login: String,
}

/// The logins gh named, without blank ones (a deleted account has none).
fn assignee_logins(assignees: Option<Vec<GhOwner>>) -> Vec<String> {
    assignees
        .unwrap_or_default()
        .into_iter()
        .map(|account| account.login)
        .filter(|login| !login.trim().is_empty())
        .collect()
}

/// Label names from `gh pr list` / GraphQL, skipping blank entries.
fn pr_label_names(labels: Option<Vec<GhLabel>>) -> Vec<String> {
    labels
        .unwrap_or_default()
        .into_iter()
        .map(|label| label.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

#[derive(Debug, Deserialize)]
struct GhReview {
    #[serde(rename = "submittedAt", default)]
    submitted_at: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    author: Option<GhAuthor>,
}

/// The login of a pull request's author; empty when there is none to name. gh
/// takes an author with no id for an app, so a deleted account arrives as the
/// bare prefix `app/`.
fn pr_author_login(author: Option<GhAuthor>) -> String {
    author
        .map(|a| a.login)
        .filter(|login| login != "app/")
        .unwrap_or_default()
}

/// Whether two logins gh reported are one account. gh prefixes a bot with
/// `app/` as a pull request's author but not as a review's.
fn same_gh_account(a: &str, b: &str) -> bool {
    let bare = |login: &str| login.strip_prefix("app/").unwrap_or(login).to_string();
    let (a, b) = (bare(a), bare(b));
    !a.is_empty() && a.eq_ignore_ascii_case(&b)
}

/// Earliest submitted review timestamp, or empty when there is none.
///
/// RFC 3339 timestamps from one source sort correctly as strings, so this
/// avoids pulling in date parsing for a comparison. PENDING reviews are
/// excluded: they have not been submitted, and counting one as a review would
/// report a PR as reviewed when nobody has looked at it. The author's own
/// entries are excluded for the same reason: GitHub records an author's inline
/// comment or reply as a COMMENTED review. A review whose author is unknown
/// still counts, since nothing says it is theirs.
fn earliest_review(reviews: &Option<Vec<GhReview>>, pr_author: &str) -> String {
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
        .filter(|review| {
            !review
                .author
                .as_ref()
                .is_some_and(|author| same_gh_account(&author.login, pr_author))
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
        "PENDING" | "IN_PROGRESS" | "QUEUED" | "EXPECTED" | "WAITING" | "REQUESTED"
    )
}

/// The terminal states that do not block. `SKIPPED` and `NEUTRAL` are
/// non-blocking by GitHub's own rules; a state in none of the three lists is
/// one we do not know and must never read as passing. `COMPLETED` is such a one:
/// it is a status, read only when the check has no conclusion.
fn check_state_is_passing(state: &str) -> bool {
    matches!(state, "SUCCESS" | "NEUTRAL" | "SKIPPED")
}

/// A string property of a check entry, with `null` and `""` read as absent: a
/// CheckRun in progress carries an empty conclusion, and the fallback to
/// `status` must still happen.
fn check_str<'a>(check: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    check
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CheckCounts {
    passed: u32,
    failed: u32,
    pending: u32,
    total: u32,
    truncated: bool,
}

fn summarize_check_counts(value: &Option<serde_json::Value>) -> CheckCounts {
    let Some(v) = value else {
        return CheckCounts::default();
    };
    let checks: Vec<&serde_json::Value> = match v {
        serde_json::Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    let mut counts = CheckCounts::default();
    for check in checks {
        let state = check_str(check, "state")
            .or_else(|| check_str(check, "conclusion"))
            .or_else(|| check_str(check, "status"))
            .unwrap_or("")
            .to_ascii_uppercase();
        counts.total = counts.total.saturating_add(1);
        if check_state_is_failure(&state) {
            counts.failed = counts.failed.saturating_add(1);
        } else if check_state_is_pending(&state) {
            counts.pending = counts.pending.saturating_add(1);
        } else if check_state_is_passing(&state) {
            counts.passed = counts.passed.saturating_add(1);
        }
    }
    counts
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
        let state = check_str(check, "state")
            .or_else(|| check_str(check, "conclusion"))
            .or_else(|| check_str(check, "status"))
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
        } else if !check_state_is_passing(&state) {
            unknown = true;
        }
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
pub(crate) fn bounded_error(message: String) -> String {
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
    #[serde(default)]
    assignees: Option<Vec<GhOwner>>,
}

fn list_issues(remote: &GitHubRepoRef) -> Result<(Vec<IssueInfo>, bool), CommandError> {
    const DISPLAY_LIMIT: usize = 50;
    let fetch_limit = (DISPLAY_LIMIT + 1).to_string();
    let stdout = run_gh(
        remote,
        &[
            "issue",
            "list",
            "--state",
            "open",
            "--limit",
            &fetch_limit,
            "--json",
            "number,title,state,url,labels,updatedAt,author,assignees",
        ],
        Duration::from_secs(45),
        None,
    )?;
    parse_issue_list(&stdout, DISPLAY_LIMIT).map_err(CommandError::from)
}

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
            assignees: assignee_logins(issue.assignees),
        })
        .collect();
    Ok((issues, truncated))
}

/// Login `gh` is signed in as on this remote's host.
///
/// A short deadline: it runs beside listings that take far longer, and a
/// context without it is still whole.
fn viewer_login(remote: &GitHubRepoRef) -> Option<String> {
    let output = capture_gh_api(remote, "user", Duration::from_secs(10)).ok()?;
    if !output.success {
        return None;
    }
    parse_viewer_login(&output.stdout)
}

fn parse_viewer_login(stdout: &[u8]) -> Option<String> {
    let user: GhOwner = serde_json::from_slice(stdout).ok()?;
    let login = user.login.trim();
    (!login.is_empty()).then(|| login.to_string())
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

/// Most issues [`read_issue_texts`] reads in one call: a whole issue listing.
const MAX_ISSUE_TEXTS: usize = 50;

/// Builds the GraphQL query for the text of `numbers`, one alias per issue, so
/// importing a whole listing is one `gh` call. The numbers are integers, so they
/// are safe to embed; `$owner` and `$name` travel as raw variables.
fn issue_texts_graphql_query(numbers: &[u64]) -> String {
    let issues: String = numbers
        .iter()
        .map(|n| format!(" i{n}: issue(number: {n}) {{ number body }}"))
        .collect();
    format!(
        "query($owner: String!, $name: String!) {{ \
         repository(owner: $owner, name: $name) {{{issues} }} }}"
    )
}

/// Parses the answer to [`issue_texts_graphql_query`]. An issue GitHub could not
/// give is left out of the result, so the caller can tell it from an empty body.
fn parse_issue_texts(numbers: &[u64], stdout: &str) -> Result<Vec<IssueTextInfo>, String> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|error| format!("GitHub returned invalid issue data: {error}"))?;
    let Some(repository) = value.pointer("/data/repository").and_then(Value::as_object) else {
        let message = value
            .pointer("/errors/0/message")
            .and_then(Value::as_str)
            .unwrap_or("GitHub returned no issue text");
        return Err(bounded_error(message.to_string()));
    };
    Ok(numbers
        .iter()
        .filter_map(|&number| {
            let raw = repository
                .get(&format!("i{number}"))?
                .get("body")
                .and_then(Value::as_str)?;
            let (body, body_truncated) = cap_gh_body(&strip_outbox_marker(raw));
            Some(IssueTextInfo {
                number,
                body,
                body_truncated,
            })
        })
        .collect())
}

/// Reads the text of up to [`MAX_ISSUE_TEXTS`] issues in one `gh` call.
/// Read-only. An issue missing from the result could not be read.
pub fn read_issue_texts(
    repo_path: &str,
    numbers: &[u64],
) -> Result<Vec<IssueTextInfo>, CommandError> {
    let mut wanted = numbers.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.first() == Some(&0) {
        return Err("Invalid issue number".into());
    }
    if wanted.len() > MAX_ISSUE_TEXTS {
        return Err(format!("At most {MAX_ISSUE_TEXTS} issues can be read at once").into());
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let out = capture_gh_graphql(
        &remote,
        &issue_texts_graphql_query(&wanted),
        Duration::from_secs(30),
    )?;
    // gh exits non-zero when one issue is gone but still prints the others.
    match parse_issue_texts(&wanted, &out.stdout_text()) {
        Ok(texts) => Ok(texts),
        Err(_) if !out.success => Err(bounded_error(gh_api_error_message(&out)).into()),
        Err(error) => Err(error.into()),
    }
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

/// Default and maximum number of pull requests fetched per page.
pub const PR_PAGE_DEFAULT_SIZE: usize = 50;
pub const PR_PAGE_MAX_SIZE: usize = 50;
/// Display cap for [`list_pull_requests_for_repo`]. One extra row is fetched so a
/// capped result is flagged instead of silently looking complete.
const PR_DISPLAY_LIMIT: usize = PR_PAGE_MAX_SIZE;

/// What every pull-request listing asks gh for, and exactly what
/// [`GhPullRequest`] reads. One list, because a field added to one listing only
/// would be blank in the other with nothing said.
///
/// Every name is verified against `gh pr list --json` with no arguments, which
/// prints the valid set. A field gh does not know fails the WHOLE listing, not
/// just that column. `scripts/gh-json-fields-contract.test.ts` pins both.
const PR_LIST_JSON_FIELDS: &str = "number,title,state,headRefName,headRefOid,baseRefName,url,isDraft,statusCheckRollup,createdAt,updatedAt,reviewDecision,reviews,isCrossRepository,headRepositoryOwner,assignees,author,additions,deletions,changedFiles,labels";

/// Lists pull requests for `repo_path` with a caller-supplied state (`open`,
/// `closed`, `merged`, `all`) and display cap.
pub fn list_pull_requests_for_repo(
    repo_path: &str,
    state: &str,
    limit: usize,
) -> Result<(Vec<PullRequestInfo>, bool), CommandError> {
    let valid_state = match state {
        "open" | "closed" | "merged" | "all" => state,
        _ => return Err("state must be one of: open, closed, merged, all".into()),
    };
    list_pull_requests_matching(repo_path, valid_state, None, limit)
}

/// Longest pull request search accepted. GitHub's own limit is 256 characters.
const MAX_PR_SEARCH_CHARS: usize = 256;

/// Judges what a person typed as a search before it reaches `gh`. GitHub reads
/// the qualifiers in it (`author:`, `label:`, `review-requested:@me`, ...).
fn validate_pr_search(search: &str) -> Result<&str, String> {
    let search = search.trim();
    if search.is_empty() {
        return Err("The search is empty".into());
    }
    if search.chars().count() > MAX_PR_SEARCH_CHARS {
        return Err(format!(
            "The search is longer than {MAX_PR_SEARCH_CHARS} characters"
        ));
    }
    if search
        .chars()
        .any(|c| is_unsafe_gh_control_or_bidi(c, false))
    {
        return Err("The search contains hidden or control characters".into());
    }
    if names_search_scope(search) {
        return Err(
            "The search already looks in this repository only; leave out repo:, org:, user: and owner:"
                .into(),
        );
    }
    Ok(search)
}

/// Whether `search` names a repository or an owner. GitHub adds that scope to
/// the one `gh` sends, and a row from another repository would be opened and
/// merged by its number in this one. A leading `-` only narrows, so it is fine.
fn names_search_scope(search: &str) -> bool {
    search
        .split(|c: char| c.is_whitespace() || c == '(')
        .map(|word| word.trim_start_matches('"').to_ascii_lowercase())
        .any(|word| {
            ["repo:", "org:", "user:", "owner:"]
                .iter()
                .any(|scope| word.len() > scope.len() && word.starts_with(scope))
        })
}

/// Asks GitHub for the pull requests of `state` that match `search`, so one no
/// loaded page holds can be found. One bounded, read-only `gh` call, made only
/// when a person asks.
pub fn search_pull_requests(
    repo_path: &str,
    state: PrState,
    search: &str,
) -> Result<PullRequestSearch, CommandError> {
    let search = validate_pr_search(search)?;
    // gh counts a merged pull request as closed; the Closed listing does not.
    let query = match state {
        PrState::Closed => format!("{search} is:unmerged"),
        PrState::Open | PrState::Merged | PrState::All => search.to_string(),
    };
    let (pull_requests, truncated) =
        list_pull_requests_matching(repo_path, state.gh_state(), Some(&query), PR_DISPLAY_LIMIT)?;
    Ok(PullRequestSearch {
        pull_requests,
        truncated,
    })
}

/// The one `gh pr list` call: a listing, or with `search` what GitHub finds.
fn list_pull_requests_matching(
    repo_path: &str,
    state: &str,
    search: Option<&str>,
    limit: usize,
) -> Result<(Vec<PullRequestInfo>, bool), CommandError> {
    let clamped = limit.clamp(1, PR_DISPLAY_LIMIT);
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let fetch_limit = (clamped + 1).to_string();
    let stdout = run_gh(
        &remote,
        &pr_list_leading_args(state, search, &fetch_limit),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    parse_pr_list(&stdout, clamped).map_err(CommandError::from)
}

/// The `gh pr list` arguments. `search` is one argument whatever it holds, so
/// nothing in it can become a flag.
fn pr_list_leading_args<'a>(
    state: &'a str,
    search: Option<&'a str>,
    fetch_limit: &'a str,
) -> Vec<&'a str> {
    let mut args = vec![
        "pr",
        "list",
        "--state",
        state,
        "--limit",
        fetch_limit,
        "--json",
        PR_LIST_JSON_FIELDS,
    ];
    if let Some(search) = search {
        args.extend(["--search", search]);
    }
    args
}

/// Bounds a requested PR page size to `1..=PR_PAGE_MAX_SIZE`, defaulting to
/// `PR_PAGE_DEFAULT_SIZE` so no caller can request an unbounded response.
pub fn bounded_pr_page_size(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(PR_PAGE_DEFAULT_SIZE)
        .clamp(1, PR_PAGE_MAX_SIZE)
}

/// Validates an optional pagination cursor before passing it to `gh` or a
/// forge HTTP endpoint. Empty/whitespace-only cursors normalize to `None`.
pub(crate) fn sanitize_pr_cursor(cursor: Option<&str>) -> Result<Option<&str>, CommandError> {
    let Some(raw) = cursor else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 512 || trimmed.chars().any(|c| c.is_control()) {
        return Err(CommandError::from("Invalid pagination cursor"));
    }
    Ok(Some(trimmed))
}

/// Builds the GraphQL query for one page of pull requests in `state`.
///
/// Order, field set and nested page sizes follow what `gh pr list --json` sends,
/// so a row reads the same whichever listing fetched it.
///
/// `state` is an enum literal and `page_size` is clamped to `1..=50`, so both
/// are safe to embed directly while `$owner`, `$name`, and optional `$after`
/// travel as raw `-f` variables.
pub(crate) fn pr_list_graphql_query(state: PrState, page_size: usize, has_cursor: bool) -> String {
    let bounded = page_size.clamp(1, PR_PAGE_MAX_SIZE);
    let gql_state = state.github_graphql_state();
    let (var_decl, after_arg) = if has_cursor {
        (", $after: String!", ", after: $after")
    } else {
        ("", "")
    };
    format!(
        "query($owner: String!, $name: String!{var_decl}) {{\
         repository(owner: $owner, name: $name) {{\
           pullRequests(states: [{gql_state}], first: {bounded}{after_arg}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{\
             totalCount \
             pageInfo {{ hasNextPage endCursor }} \
             nodes {{\
               number title state headRefName headRefOid baseRefName url isDraft \
               createdAt updatedAt reviewDecision isCrossRepository \
               headRepositoryOwner {{ login }} \
               author {{ login }} additions deletions changedFiles \
               assignees(first: 20) {{ nodes {{ login }} }} \
               labels(first: 20) {{ nodes {{ name }} }} \
               reviews(first: 100) {{ nodes {{ submittedAt state author {{ login }} }} }} \
               commits(last: 1) {{\
                 nodes {{\
                   commit {{\
                     statusCheckRollup {{\
                       state \
                       contexts(first: 100) {{\
                         pageInfo {{ hasNextPage }} \
                         nodes {{\
                           __typename \
                           ... on CheckRun {{ conclusion status }} \
                           ... on StatusContext {{ state }}\
                         }}\
                       }}\
                     }}\
                   }}\
                 }}\
               }}\
             }}\
           }}\
         }}\
        }}"
    )
}

#[derive(Debug, Deserialize)]
struct GqlPrEnvelope {
    data: Option<GqlPrData>,
    #[serde(default)]
    errors: Vec<GqlErrorMessage>,
}

#[derive(Debug, Deserialize)]
struct GqlErrorMessage {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct GqlPrData {
    repository: Option<GqlPrRepository>,
}

#[derive(Debug, Deserialize)]
struct GqlPrRepository {
    #[serde(rename = "pullRequests")]
    pull_requests: Option<GqlPrConnection>,
}

#[derive(Debug, Deserialize)]
struct GqlPrConnection {
    #[serde(rename = "totalCount", default)]
    total_count: Option<u64>,
    #[serde(rename = "pageInfo")]
    page_info: GqlPageInfo,
    #[serde(default)]
    nodes: Vec<Option<GqlPrNode>>,
}

#[derive(Debug, Default, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlPrNode {
    number: u64,
    title: String,
    state: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
    #[serde(rename = "baseRefName")]
    base_ref_name: String,
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "reviewDecision", default)]
    review_decision: Option<String>,
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner", default)]
    head_repository_owner: Option<GhOwner>,
    #[serde(default)]
    author: Option<GhAuthor>,
    #[serde(default)]
    additions: Option<u64>,
    #[serde(default)]
    deletions: Option<u64>,
    #[serde(rename = "changedFiles", default)]
    changed_files: Option<u64>,
    #[serde(default)]
    assignees: Option<GqlAssigneeConnection>,
    #[serde(default)]
    labels: Option<GqlLabelConnection>,
    #[serde(default)]
    reviews: Option<GqlReviewConnection>,
    #[serde(default)]
    commits: Option<GqlCommitConnection>,
}

#[derive(Debug, Deserialize)]
struct GqlAssigneeConnection {
    #[serde(default)]
    nodes: Vec<Option<GhOwner>>,
}

#[derive(Debug, Deserialize)]
struct GqlLabelConnection {
    #[serde(default)]
    nodes: Vec<Option<GhLabel>>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewConnection {
    #[serde(default)]
    nodes: Vec<Option<GhReview>>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitConnection {
    #[serde(default)]
    nodes: Vec<Option<GqlCommitNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitNode {
    commit: Option<GqlCommit>,
}

#[derive(Debug, Deserialize)]
struct GqlCommit {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GqlStatusCheckRollup>,
}

#[derive(Debug, Deserialize)]
struct GqlStatusCheckRollup {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    contexts: Option<GqlCheckContextConnection>,
}

#[derive(Debug, Deserialize)]
struct GqlCheckContextConnection {
    #[serde(rename = "pageInfo", default)]
    page_info: GqlPageInfo,
    #[serde(default)]
    nodes: Vec<Option<serde_json::Value>>,
}

/// The `ci_status` of one GraphQL row, through the same [`summarize_checks`] the
/// `gh pr list` and `gh pr view` payloads go through.
///
/// GitHub's own `state` is judged as one more check only when the head has more
/// checks than one page holds: the rows then cannot show a failure past the page,
/// and a partial read must not come out green. The counts are then marked
/// `truncated`.
fn summarize_graphql_rollup(commits: &Option<GqlCommitConnection>) -> (String, CheckCounts) {
    let head = commits
        .as_ref()
        .and_then(|c| c.nodes.iter().flatten().next())
        .and_then(|node| node.commit.as_ref());
    let Some(head) = head else {
        return (summarize_checks(&None), CheckCounts::default());
    };
    let mut checks = Vec::new();
    let mut counts = CheckCounts::default();
    if let Some(rollup) = head.status_check_rollup.as_ref() {
        let mut complete = false;
        if let Some(contexts) = rollup.contexts.as_ref() {
            checks.extend(contexts.nodes.iter().flatten().cloned());
            counts = summarize_check_counts(&Some(Value::Array(checks.clone())));
            complete = !contexts.page_info.has_next_page;
            counts.truncated = !complete;
        }
        if !complete {
            checks.push(serde_json::json!({ "state": rollup.state }));
        }
    }
    (summarize_checks(&Some(Value::Array(checks))), counts)
}

/// Parses one GraphQL `repository.pullRequests` page response into a
/// [`PullRequestPage`].
pub fn parse_pr_graphql_page(stdout: &[u8], state: PrState) -> Result<PullRequestPage, String> {
    let envelope: GqlPrEnvelope = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request output: {e}"))?;
    let conn = envelope
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_requests);
    let Some(conn) = conn else {
        let msg = envelope
            .errors
            .into_iter()
            .map(|e| e.message)
            .find(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "GitHub GraphQL response omitted pullRequests".into());
        return Err(bounded_error(msg));
    };

    let pull_requests = conn
        .nodes
        .into_iter()
        .flatten()
        .map(|pr| {
            let reviews: Option<Vec<GhReview>> =
                pr.reviews.map(|r| r.nodes.into_iter().flatten().collect());
            let author = pr_author_login(pr.author);
            let (ci_status, check_counts) = summarize_graphql_rollup(&pr.commits);
            PullRequestInfo {
                number: pr.number,
                title: sanitize_gh_title(&pr.title),
                state: pr.state,
                head_ref: pr.head_ref_name,
                base_ref: pr.base_ref_name,
                url: pr.url,
                is_draft: pr.is_draft,
                ci_status,
                first_review_at: earliest_review(&reviews, &author),
                created_at: pr.created_at.unwrap_or_default(),
                updated_at: pr.updated_at.unwrap_or_default(),
                review_decision: pr.review_decision.unwrap_or_default(),
                is_cross_repository: pr.is_cross_repository,
                head_owner: pr
                    .head_repository_owner
                    .map(|o| o.login)
                    .unwrap_or_default(),
                head_oid: pr.head_ref_oid,
                author,
                additions: pr.additions,
                deletions: pr.deletions,
                changed_files: pr.changed_files,
                assignees: assignee_logins(
                    pr.assignees
                        .map(|a| a.nodes.into_iter().flatten().collect()),
                ),
                labels: pr_label_names(pr.labels.map(|l| l.nodes.into_iter().flatten().collect())),
                checks_passed: check_counts.passed,
                checks_failed: check_counts.failed,
                checks_pending: check_counts.pending,
                checks_total: check_counts.total,
                checks_truncated: check_counts.truncated,
            }
        })
        .collect();

    let end_cursor = conn.page_info.end_cursor.filter(|c| !c.trim().is_empty());

    Ok(PullRequestPage {
        pull_requests,
        has_next_page: conn.page_info.has_next_page && end_cursor.is_some(),
        end_cursor,
        total_count: conn.total_count,
        state,
    })
}

fn list_pull_requests_page(
    remote: &GitHubRepoRef,
    state: PrState,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PullRequestPage, CommandError> {
    let cursor = sanitize_pr_cursor(cursor)?;
    let query = pr_list_graphql_query(state, page_size, cursor.is_some());
    let mut vars: Vec<(&str, &str)> = Vec::new();
    if let Some(after) = cursor {
        vars.push(("after", after));
    }
    let captured = capture_gh_graphql_with_vars(remote, &query, &vars, Duration::from_secs(45))?;
    if !captured.success {
        return Err(gh_api_error_message(&captured).into());
    }
    parse_pr_graphql_page(&captured.stdout, state).map_err(CommandError::from)
}

/// Fetches a single page of pull requests for `repo_path`, supporting GitHub
/// (via cursor-paginated GraphQL) as well as GitLab and Bitbucket remotes.
pub fn load_pull_request_page(
    repo_path: &str,
    state: PrState,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<PullRequestPage, CommandError> {
    let bounded = bounded_pr_page_size(page_size);
    let cursor = sanitize_pr_cursor(cursor)?;
    if let Some(remote) = discover_github_remote(repo_path)? {
        if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
            return Err(reason.into());
        }
        return list_pull_requests_page(&remote, state, cursor, bounded);
    }
    if let Some(forge_remote) = forge::discover_forge_remote(repo_path)? {
        if forge_remote.kind != forge::ForgeKind::GitHub {
            return forge::load_non_github_pr_page(&forge_remote, state, cursor, bounded);
        }
    }
    Err("No supported remote configured".into())
}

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

/// Display cap for the recent workflow-run list; one extra row is fetched so
/// capping is reported, matching every other section's convention.
const RUN_DISPLAY_LIMIT: usize = 20;

fn list_workflow_runs(
    remote: &GitHubRepoRef,
) -> Result<(Vec<WorkflowRunInfo>, bool), CommandError> {
    let fetch_limit = (RUN_DISPLAY_LIMIT + 1).to_string();
    let stdout = run_gh(
        remote,
        &[
            "run",
            "list",
            "--limit",
            &fetch_limit,
            "--json",
            "databaseId,name,status,conclusion,headBranch,url,createdAt,displayTitle,startedAt,updatedAt,headSha,event",
        ],
        Duration::from_secs(45),
        None,
    )?;
    parse_workflow_runs(&stdout, RUN_DISPLAY_LIMIT).map_err(CommandError::from)
}

/// The most checks of one pull request `gh pr list` reads. It does not say when
/// there are more.
const GH_CHECKS_PAGE: u32 = 100;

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
        .map(|pr| {
            let author = pr_author_login(pr.author);
            let mut check_counts = summarize_check_counts(&pr.status_check_rollup);
            let mut ci_status = summarize_checks(&pr.status_check_rollup);
            if check_counts.total >= GH_CHECKS_PAGE {
                // A full page may have been cut, and what was cut may have failed.
                check_counts.truncated = true;
                if ci_status == "success" {
                    ci_status = "unknown".into();
                }
            }
            PullRequestInfo {
                number: pr.number,
                title: sanitize_gh_title(&pr.title),
                state: pr.state,
                head_ref: pr.head_ref_name,
                base_ref: pr.base_ref_name,
                url: pr.url,
                is_draft: pr.is_draft,
                ci_status,
                first_review_at: earliest_review(&pr.reviews, &author),
                created_at: pr.created_at.unwrap_or_default(),
                updated_at: pr.updated_at.unwrap_or_default(),
                review_decision: pr.review_decision.unwrap_or_default(),
                is_cross_repository: pr.is_cross_repository,
                head_owner: pr
                    .head_repository_owner
                    .map(|o| o.login)
                    .unwrap_or_default(),
                head_oid: pr.head_ref_oid,
                author,
                additions: pr.additions,
                deletions: pr.deletions,
                changed_files: pr.changed_files,
                assignees: assignee_logins(pr.assignees),
                labels: pr_label_names(pr.labels),
                checks_passed: check_counts.passed,
                checks_failed: check_counts.failed,
                checks_pending: check_counts.pending,
                checks_total: check_counts.total,
                checks_truncated: check_counts.truncated,
            }
        })
        .collect();
    Ok((prs, truncated))
}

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

/// Leading argv for `gh release list`, before the repo-pinning flags.
///
/// `url` must not be requested: it is not one of `gh release list`'s JSON
/// fields, so asking for it fails the whole listing ("Unknown JSON field"),
/// which used to degrade every release panel into an error. Release URLs are
/// rebuilt from tag names by [`parse_release_list`] instead.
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

fn list_releases(remote: &GitHubRepoRef) -> Result<(Vec<ReleaseInfo>, bool), CommandError> {
    let fetch_limit = (RELEASE_DISPLAY_LIMIT + 1).to_string();
    let leading = release_list_leading_args(&fetch_limit);
    let refs: Vec<&str> = leading.iter().map(String::as_str).collect();
    let stdout = run_gh(remote, &refs, Duration::from_secs(45), None)?;
    parse_release_list(&stdout, &remote.html_url(), RELEASE_DISPLAY_LIMIT)
        .map_err(CommandError::from)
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
        partial_tiers: Vec::new(),
        error,
        unavailable_reason,
    }
}

/// What listing one alert family produced: the capped rows, whether more
/// exist, and which severity tiers could not be read.
struct AlertList<T> {
    alerts: Vec<T>,
    truncated: bool,
    partial_tiers: Vec<String>,
}

impl<T> AlertList<T> {
    /// A list missing a tier is a lower bound whatever the cap said, so the
    /// consumer's "at least N" wording follows from `truncated`.
    fn new(alerts: Vec<T>, truncated: bool, partial_tiers: Vec<String>) -> Self {
        Self {
            truncated: truncated || !partial_tiers.is_empty(),
            alerts,
            partial_tiers,
        }
    }
}

fn list_dependabot_alerts(
    remote: &GitHubRepoRef,
) -> Result<AlertList<DependabotAlertInfo>, CommandError> {
    let endpoint = format!(
        "repos/{}/{}/dependabot/alerts?state=open",
        remote.owner, remote.name
    );
    let fetched =
        fetch_alerts_worst_first(remote, &endpoint, &["critical", "high", "medium", "low"])?;
    let (alerts, truncated) = parse_dependabot_alerts(&fetched.text, ALERT_DISPLAY_LIMIT)?;
    Ok(AlertList::new(alerts, truncated, fetched.partial_tiers))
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
fn fetch_alerts_worst_first(
    remote: &GitHubRepoRef,
    endpoint: &str,
    tiers: &[&str],
) -> Result<AlertFetch, CommandError> {
    let page =
        |query: &str, per_page: usize, timeout: Duration| -> Result<Vec<Value>, CommandError> {
            let out = capture_gh_api(
                remote,
                &format!("{endpoint}&per_page={per_page}{query}"),
                timeout,
            )?;
            if !out.success {
                return Err(gh_api_error_message(&out).into());
            }
            match serde_json::from_str::<Value>(out.stdout_text().trim()) {
                Ok(Value::Array(rows)) => Ok(rows),
                Ok(_) => Err("alerts payload must be an array".into()),
                Err(error) => Err(format!("could not parse gh alerts output: {error}").into()),
            }
        };
    collect_alerts_worst_first(&page, tiers, Instant::now() + ALERT_FETCH_DEADLINE)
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
    let mut args: Vec<String> = vec!["api".to_string(), endpoint.to_string()];
    args.extend(api_host_flags(remote));
    capture_gh_args(&args, timeout)
}

/// [`capture_gh_api`] for a text response that may hold terminal colors, as job
/// logs do. Newer gh refuses to print those unless told to, and older gh does
/// not know the flag, so it is sent only once gh has asked for it. The caller
/// strips the sequences.
pub(crate) fn capture_gh_api_text(
    remote: &GitHubRepoRef,
    endpoint: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    let first = capture_gh_api(remote, endpoint, timeout)?;
    if first.success || !first.stderr_text().contains(ALLOW_ESCAPES_FLAG) {
        return Ok(first);
    }
    let mut args = vec![
        "api".to_string(),
        ALLOW_ESCAPES_FLAG.to_string(),
        endpoint.to_string(),
    ];
    args.extend(api_host_flags(remote));
    capture_gh_args(&args, timeout)
}

const ALLOW_ESCAPES_FLAG: &str = "--allow-escape-sequences";

/// Argv of a read-only `gh api graphql` call for this remote with optional
/// extra raw string variables (`-f`, never `-F`).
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
    for (key, value) in extra_vars {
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

/// Runs one read-only `gh api graphql` call pinned to this remote's host.
fn capture_gh_graphql(
    remote: &GitHubRepoRef,
    query: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    capture_gh_args(&gh_graphql_args(remote, query), timeout)
}

fn capture_gh_args(args: &[String], timeout: Duration) -> Result<CapturedOutput, CommandError> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    capture_command("gh", &refs, None, timeout, &[])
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
pub(crate) fn gh_api_error_message(output: &CapturedOutput) -> String {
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
    // Official REST: GET /repos/{owner}/{repo}/code-scanning/alerts
    // Query params confirmed: state, per_page (max 100), ref, tool_name,
    // severity, page. We request open alerts, worst first when there are more
    // than one page, and one extra row so a cap is reported rather than
    // silently looking complete. Auth is the same `gh api` session Dependabot
    // uses — no second token path.
    let endpoint = format!(
        "repos/{}/{}/code-scanning/alerts?state=open",
        remote.owner, remote.name
    );
    let fetched = fetch_alerts_worst_first(
        remote,
        &endpoint,
        &[
            "critical", "high", "error", "medium", "warning", "low", "note",
        ],
    )?;
    let (alerts, truncated) = parse_code_scanning_alerts(&fetched.text, ALERT_DISPLAY_LIMIT)?;
    Ok(AlertList::new(alerts, truncated, fetched.partial_tiers))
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
///
/// The two joining controls stay: without U+200D a joined emoji falls apart
/// into its parts, and without U+200C Persian and Indic words change shape.
/// The hidden table drops them because it was made for one-line banners, and
/// titles still do.
pub(crate) fn sanitize_gh_body(body: &str) -> String {
    body.chars().filter(|&c| !is_hidden_in_gh_body(c)).collect()
}

/// Whether [`sanitize_gh_body`] leaves `c` out.
fn is_hidden_in_gh_body(c: char) -> bool {
    !matches!(c, '\u{200C}' | '\u{200D}') && is_unsafe_gh_control_or_bidi(c, true)
}

/// The first `max` bytes of `text`, cut on a char boundary, and whether
/// anything was cut. For text a person reads from the top; [`bounded_error`]
/// keeps the end instead, which is where stderr puts the reason.
pub(crate) fn head_cut(mut text: String, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    (text, true)
}

/// [`head_cut`] for text shown as Markdown: a hidden comment the cut falls in
/// stays hidden, rather than its open half being shown.
pub(crate) fn markdown_cut(text: String, max: usize) -> (String, bool) {
    let (mut text, cut) = head_cut(text, max);
    if cut {
        let kept = crate::markdown::without_cut_comment(&text).len();
        text.truncate(kept);
    }
    (text, cut)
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

/// One structured check entry from `gh pr view --json statusCheckRollup`.
///
/// Preserves both modern GitHub Actions `CheckRun` entries (`name`, `status`,
/// `conclusion`, `detailsUrl`, `workflowName`) and legacy `StatusContext`
/// entries (`context`, `state`, `targetUrl`) so the UI and MCP can inspect
/// individual checks without losing granularity to the aggregate `ci_status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCheckRun {
    pub name: String,
    /// Lifecycle status (`COMPLETED`, `IN_PROGRESS`, `QUEUED`, `PENDING`, `UNKNOWN`, …).
    pub status: String,
    /// Terminal verdict (`SUCCESS`, `FAILURE`, `NEUTRAL`, `SKIPPED`, `TIMED_OUT`,
    /// `CANCELLED`, `ACTION_REQUIRED`, `STARTUP_FAILURE`, `STALE`, or empty while running).
    pub conclusion: String,
    /// Numeric GitHub Check Run ID when present in `databaseId` or `detailsUrl`,
    /// used for on-demand annotation fetches via `gh api`.
    pub check_run_id: Option<u64>,
    /// Numeric GitHub Actions workflow run ID derived from `detailsUrl`
    /// (`/actions/runs/<run_id>/job/<job_id>`), used for rerun/cancel controls.
    #[serde(default)]
    pub workflow_run_id: Option<u64>,
    /// True only when the check run is backed by a GitHub Actions job URL
    /// (`/actions/runs/<run_id>/job/<job_id>` on a GitHub host), guarding
    /// `/actions/jobs/{id}/logs` calls against 404s on third-party check runs.
    #[serde(default)]
    pub is_actions_job: bool,
    pub details_url: String,
    pub workflow_name: String,
    /// Normalized bucket: `pass`, `fail`, `pending`, `skipping`, or `unknown`.
    pub bucket: String,
}

/// One diagnostic annotation returned by GitHub's Check Runs annotations API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunAnnotation {
    pub path: String,
    pub start_line: u64,
    pub end_line: u64,
    pub annotation_level: String,
    pub title: String,
    pub message: String,
}

/// Bounded report for on-demand Check Run annotations (`gh api .../check-runs/{id}/annotations`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunAnnotationsReport {
    pub available: bool,
    pub check_run_id: u64,
    pub annotations: Vec<CheckRunAnnotation>,
    pub truncated: bool,
    pub error: Option<String>,
}

/// Maximum number of annotations returned for one Check Run.
const MAX_CHECK_RUN_ANNOTATIONS: usize = 50;

/// Longest annotation message returned, counted before the note that says it
/// was cut.
const MAX_ANNOTATION_MESSAGE_BYTES: usize = 4 * 1024;

/// What a cut annotation ends with, so its end never reads as the whole message.
const ANNOTATION_CUT_NOTE: &str = "\n[Cut here. The rest is on GitHub.]";

/// An annotation's message for display: its beginning, because the first line
/// states the problem, with a visible note when the rest was left out.
fn annotation_message(raw: &str) -> String {
    let (mut message, cut) = head_cut(sanitize_gh_body(raw), MAX_ANNOTATION_MESSAGE_BYTES);
    if cut {
        message.push_str(ANNOTATION_CUT_NOTE);
    }
    message
}

/// Extracts `(workflow_run_id, is_actions_job)` from a GitHub Actions job URL
/// of the form `https://<github-host>/<owner>/<repo>/actions/runs/<run_id>/job/<job_id>`.
pub(crate) fn extract_actions_run_info_from_url(url: &str) -> (Option<u64>, bool) {
    let trimmed = url.split(['?', '#']).next().unwrap_or(url);
    let Some(host) = trimmed
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
    else {
        return (None, false);
    };
    if !is_github_host(host) {
        return (None, false);
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    for window in segments.windows(5) {
        if window[0] == "actions" && window[1] == "runs" && window[3] == "job" {
            if let (Ok(run_id), Ok(job_id)) = (window[2].parse::<u64>(), window[4].parse::<u64>()) {
                if run_id > 0 && job_id > 0 {
                    return (Some(run_id), true);
                }
            }
        }
    }
    (None, false)
}

/// Extracts a numeric GitHub Check Run ID from a `detailsUrl` such as
/// `https://github.com/owner/repo/actions/runs/111/job/222` or
/// `https://github.com/owner/repo/runs/222`.
///
/// Only a GitHub URL names one: another CI service's `/runs/1234` is a number
/// of its own, and asking GitHub about it would fetch an unrelated check.
pub(crate) fn extract_check_run_id_from_url(url: &str) -> Option<u64> {
    let trimmed = url.split(['?', '#']).next().unwrap_or(url);
    let host = trimmed
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())?;
    if !is_github_host(host) {
        return None;
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    // Prefer `/job/<id>` over `/runs/<id>` because Actions URLs carry both
    // the workflow run ID and the check run (job) ID.
    for marker in ["job", "runs"] {
        for window in segments.windows(2) {
            if window[0] == marker {
                if let Ok(id) = window[1].parse::<u64>() {
                    if id > 0 {
                        return Some(id);
                    }
                }
            }
        }
    }
    None
}

fn classify_check_bucket(status: &str, conclusion: &str) -> String {
    let effective = if !conclusion.is_empty() {
        conclusion
    } else {
        status
    };
    if effective.is_empty() {
        "unknown".into()
    } else if check_state_is_failure(effective) {
        "fail".into()
    } else if check_state_is_pending(effective) {
        "pending".into()
    } else if matches!(effective, "SKIPPED" | "NEUTRAL") {
        "skipping".into()
    } else if check_state_is_passing(effective) {
        "pass".into()
    } else {
        "unknown".into()
    }
}

/// Parses every entry from `statusCheckRollup` into structured [`PullRequestCheckRun`] rows.
pub(crate) fn parse_check_runs(value: &Option<Value>) -> Vec<PullRequestCheckRun> {
    let Some(v) = value else {
        return Vec::new();
    };
    let items: Vec<&Value> = match v {
        Value::Array(arr) => arr.iter().collect(),
        Value::Null => return Vec::new(),
        other => vec![other],
    };
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let name = entry
            .get("name")
            .or_else(|| entry.get("context"))
            .and_then(Value::as_str)
            .map(sanitize_gh_title)
            .unwrap_or_default();
        let raw_status = check_str(entry, "status")
            .unwrap_or("")
            .to_ascii_uppercase();
        let raw_conclusion = check_str(entry, "conclusion")
            .unwrap_or("")
            .to_ascii_uppercase();
        let raw_state = check_str(entry, "state").unwrap_or("").to_ascii_uppercase();

        // StatusContext entries only carry `state` (`SUCCESS`, `FAILURE`, `PENDING`, `ERROR`).
        let (status, conclusion) = if raw_status.is_empty() && raw_conclusion.is_empty() {
            if check_state_is_pending(&raw_state) {
                (raw_state.clone(), String::new())
            } else if !raw_state.is_empty() {
                ("COMPLETED".to_string(), raw_state.clone())
            } else {
                ("UNKNOWN".to_string(), String::new())
            }
        } else {
            (
                if raw_status.is_empty() {
                    "COMPLETED".to_string()
                } else {
                    raw_status
                },
                raw_conclusion,
            )
        };

        let details_url = entry
            .get("detailsUrl")
            .or_else(|| entry.get("targetUrl"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let workflow_name = entry
            .get("workflowName")
            .and_then(Value::as_str)
            .map(sanitize_gh_title)
            .unwrap_or_default();
        // A commit status is not a check run, whatever its target URL looks
        // like. gh names the kind; the key is the fallback for an entry
        // without it, since only a status has a `context`.
        let is_status_context = match entry.get("__typename").and_then(Value::as_str) {
            Some(kind) => kind == "StatusContext",
            None => entry.get("context").is_some(),
        };
        let check_run_id = if is_status_context {
            None
        } else {
            entry
                .get("databaseId")
                .and_then(Value::as_u64)
                .filter(|id| *id > 0)
                .or_else(|| extract_check_run_id_from_url(&details_url))
        };
        let (workflow_run_id, is_actions_job) = if is_status_context {
            (None, false)
        } else {
            extract_actions_run_info_from_url(&details_url)
        };
        let bucket = classify_check_bucket(&status, &conclusion);

        out.push(PullRequestCheckRun {
            name: if name.is_empty() {
                "Unnamed check".to_string()
            } else {
                name
            },
            status,
            conclusion,
            check_run_id,
            workflow_run_id,
            is_actions_job,
            details_url,
            workflow_name,
            bucket,
        });
    }
    out
}

#[derive(Debug, Deserialize)]
struct GhCheckRunAnnotation {
    #[serde(default)]
    path: String,
    #[serde(default)]
    start_line: u64,
    #[serde(default)]
    end_line: u64,
    #[serde(default)]
    annotation_level: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

pub(crate) fn parse_check_run_annotations(
    check_run_id: u64,
    stdout: &[u8],
) -> Result<CheckRunAnnotationsReport, String> {
    let raw: Vec<GhCheckRunAnnotation> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse check-run annotations: {e}"))?;
    let truncated = raw.len() > MAX_CHECK_RUN_ANNOTATIONS;
    let annotations = raw
        .into_iter()
        .take(MAX_CHECK_RUN_ANNOTATIONS)
        .map(|a| CheckRunAnnotation {
            path: a.path,
            start_line: a.start_line,
            end_line: a.end_line,
            annotation_level: a.annotation_level,
            title: sanitize_gh_title(a.title.as_deref().unwrap_or("")),
            message: annotation_message(a.message.as_deref().unwrap_or("")),
        })
        .collect();
    Ok(CheckRunAnnotationsReport {
        available: true,
        check_run_id,
        annotations,
        truncated,
        error: None,
    })
}

/// Collects check-run annotations via an injected page fetcher `(per_page, page)`.
///
/// GitHub's check-run annotations REST endpoint caps `per_page` at 50, so a
/// single request cannot detect overflow via `per_page=51`. This requests page 1
/// with `per_page = MAX_CHECK_RUN_ANNOTATIONS` and probes page 2 with the same
/// `per_page` only when page 1 is full. If the page-2 probe fails transiently,
/// the 50 page-1 annotations are preserved instead of discarded.
fn collect_check_run_annotations<F>(
    check_run_id: u64,
    mut fetch_page: F,
) -> CheckRunAnnotationsReport
where
    F: FnMut(usize, usize) -> Result<Vec<u8>, String>,
{
    let unavailable = |error: String| CheckRunAnnotationsReport {
        available: false,
        check_run_id,
        annotations: Vec::new(),
        truncated: false,
        error: Some(bounded_error(error)),
    };
    let page1 = match fetch_page(MAX_CHECK_RUN_ANNOTATIONS, 1) {
        Ok(bytes) => bytes,
        Err(err) => return unavailable(err),
    };
    let mut report = match parse_check_run_annotations(check_run_id, &page1) {
        Ok(report) => report,
        Err(err) => return unavailable(err),
    };
    if !report.truncated && report.annotations.len() == MAX_CHECK_RUN_ANNOTATIONS {
        // Keep `per_page = MAX_CHECK_RUN_ANNOTATIONS` on page 2 because GitHub
        // computes offsets from `per_page` (`per_page=1&page=2` would return
        // item 2 instead of item 51).
        match fetch_page(MAX_CHECK_RUN_ANNOTATIONS, 2) {
            Ok(page2) => match serde_json::from_slice::<Vec<GhCheckRunAnnotation>>(&page2) {
                Ok(entries) => {
                    if !entries.is_empty() {
                        report.truncated = true;
                    }
                }
                Err(err) => {
                    log::warn!(
                        target: "github",
                        "check-run {check_run_id} page-2 truncation probe could not be parsed: {err}"
                    );
                }
            },
            Err(err) => {
                log::warn!(
                    target: "github",
                    "check-run {check_run_id} page-2 truncation probe failed: {err}"
                );
            }
        }
    }
    report
}

/// Fetches diagnostic annotations for a GitHub Check Run via `gh api`.
///
/// Always returns an explicit `available: false` report with a bounded error
/// message when `gh` is missing, the repository has no GitHub remote, or the
/// API call fails — never silently reporting zero annotations on failure.
pub fn fetch_check_run_annotations(
    repo_path: &str,
    check_run_id: u64,
) -> CheckRunAnnotationsReport {
    let unavailable = |error: String| CheckRunAnnotationsReport {
        available: false,
        check_run_id,
        annotations: Vec::new(),
        truncated: false,
        error: Some(bounded_error(error)),
    };
    if check_run_id == 0 {
        return unavailable("Invalid check run ID".to_string());
    }
    if let Err(err) = validate_repo(repo_path) {
        return unavailable(err.into_message());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return unavailable(reason);
    }
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => return unavailable("No GitHub remote configured".to_string()),
        Err(err) => return unavailable(err.into_message()),
    };
    collect_check_run_annotations(check_run_id, |per_page, page| {
        let endpoint = format!(
            "repos/{}/{}/check-runs/{check_run_id}/annotations?per_page={per_page}&page={page}",
            remote.owner, remote.name
        );
        let output = capture_gh_api(&remote, &endpoint, Duration::from_secs(30))
            .map_err(CommandError::into_message)?;
        if !output.success {
            return Err(gh_api_error_message(&output));
        }
        Ok(output.stdout)
    })
}

/// Branch-protection, review-requirement, CODEOWNERS, and unresolved
/// review-thread summary for a pull request, read via a read-only GraphQL query
/// with graceful fallback when ruleset permissions are unavailable.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrBranchProtectionSummary {
    /// True when the GraphQL branch-protection query succeeded without
    /// permission denial. False when token scopes, repository plan, or API
    /// errors prevented reading ruleset details.
    #[serde(default)]
    pub available: bool,
    /// Required status check contexts from branch protection rules.
    #[serde(default)]
    pub required_checks: Vec<String>,
    /// Required approving review count from branch protection rules (`None` when unavailable).
    #[serde(default)]
    pub required_approving_review_count: Option<u64>,
    /// People with write access whose latest review that approves or asks for
    /// changes is an approval.
    #[serde(default)]
    pub approving_review_count: u64,
    /// Whether branch protection requires review from CODEOWNERS (`None` when unavailable).
    #[serde(default)]
    pub requires_code_owner_reviews: Option<bool>,
    /// Whether CODEOWNERS approval is satisfied (`None` when unavailable or not required).
    #[serde(default)]
    pub code_owner_approval_satisfied: Option<bool>,
    /// Whether branch protection requires all review threads to be resolved (`None` when unavailable).
    #[serde(default)]
    pub requires_conversation_resolution: Option<bool>,
    /// Number of currently unresolved review threads on the pull request.
    #[serde(default)]
    pub unresolved_thread_count: u64,
    /// True when the pull request has more review threads than the summary cap fetched.
    #[serde(default)]
    pub unresolved_threads_truncated: bool,
    /// Non-fatal advisory message when GraphQL ruleset data was unavailable.
    #[serde(default)]
    pub fallback_notice: Option<String>,
}

impl PrBranchProtectionSummary {
    /// The approvals the branch protection rule requires, when too few were
    /// counted. Where the details could not be read in full (`available` is
    /// false) the count may be short, and GitHub's own approved decision counts.
    pub(crate) fn approvals_missing(&self, review_decision: &str) -> Option<u64> {
        let decided = !self.available && review_decision.trim().eq_ignore_ascii_case("APPROVED");
        self.required_approving_review_count
            .filter(|required| self.approving_review_count < *required && !decided)
    }

    /// Whether open review threads hold a merge back: only where the branch
    /// protection rule asks for every conversation to be resolved.
    pub(crate) fn unresolved_threads_block(&self) -> bool {
        self.requires_conversation_resolution == Some(true) && self.unresolved_thread_count > 0
    }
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
    /// The head branch lives in a fork. `head_ref` then names a branch of the
    /// contributor's repository, not the same-named one here.
    #[serde(default)]
    pub is_cross_repository: bool,
    /// Login of the head repository's owner; empty when gh did not say.
    #[serde(default)]
    pub head_owner: String,
    /// Individual Check Runs and Status Contexts from `statusCheckRollup`.
    #[serde(default)]
    pub checks: Vec<PullRequestCheckRun>,
    /// RFC 3339; empty when gh did not report it.
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    /// The repository this was read from, as [`gh_repo_flag_value`] names it.
    /// An action on the pull request passes it back, so it cannot land on the
    /// same number somewhere else.
    #[serde(default)]
    pub repository: String,
    /// True when GitHub auto-merge is currently enabled on this pull request.
    #[serde(default)]
    pub auto_merge_enabled: bool,
}

/// How much of a pull request's description, or of one conversation comment,
/// the detail view carries.
pub const PR_BODY_DISPLAY_BYTES: usize = 16 * 1024;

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
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner", default)]
    head_repository_owner: Option<GhOwner>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "autoMergeRequest", default)]
    auto_merge_request: Option<Value>,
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
        "number,title,state,url,isDraft,author,headRefName,baseRefName,headRefOid,body,additions,deletions,changedFiles,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,isCrossRepository,headRepositoryOwner,createdAt,updatedAt,autoMergeRequest",
    ]
}

/// Text people wrote on GitHub, cleaned and cut to what the detail view shows.
fn cap_gh_body(raw: &str) -> (String, bool) {
    markdown_cut(sanitize_gh_body(raw), PR_BODY_DISPLAY_BYTES)
}

fn parse_pr_view(stdout: &[u8]) -> Result<PullRequestDetail, String> {
    let pr: GhPullRequestDetail = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request detail: {e}"))?;
    let (body, body_truncated) = cap_gh_body(&pr.body);
    Ok(PullRequestDetail {
        number: pr.number,
        title: sanitize_gh_title(&pr.title),
        state: pr.state,
        url: pr.url,
        is_draft: pr.is_draft,
        author: pr_author_login(pr.author),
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
        ci_status: summarize_checks(&pr.status_check_rollup),
        is_cross_repository: pr.is_cross_repository,
        head_owner: pr
            .head_repository_owner
            .map(|owner| owner.login)
            .unwrap_or_default(),
        checks: parse_check_runs(&pr.status_check_rollup),
        created_at: pr.created_at.unwrap_or_default(),
        updated_at: pr.updated_at.unwrap_or_default(),
        repository: String::new(),
        auto_merge_enabled: pr.auto_merge_request.is_some(),
    })
}

const PR_BRANCH_PROTECTION_FALLBACK_NOTICE: &str = "Branch-protection ruleset details unavailable via GraphQL; falling back to merge state and review decision.";

fn build_pr_branch_protection_query(number: u64) -> String {
    format!(
        "query($owner: String!, $name: String!) {{ \
           repository(owner: $owner, name: $name) {{ \
             pullRequest(number: {number}) {{ \
               latestOpinionatedReviews(first: 50, writersOnly: true) {{ nodes {{ state }} }} \
               reviewThreads(first: 100) {{ pageInfo {{ hasNextPage }} nodes {{ isResolved }} }} \
               baseRef {{ \
                 branchProtectionRule {{ \
                   requiredApprovingReviewCount \
                   requiresCodeOwnerReviews \
                   requiresConversationResolution \
                   requiresStatusChecks \
                   requiredStatusCheckContexts \
                 }} \
               }} \
             }} \
           }} \
         }}"
    )
}

/// Parses a read-only GraphQL branch-protection response for a pull request.
///
/// Degrades gracefully when GitHub returns GraphQL permission errors or omits
/// `branchProtectionRule`, preserving any review-thread or review counts that
/// were readable and attaching an advisory `fallback_notice`.
pub(crate) fn parse_pr_branch_protection_graphql(
    stdout: &[u8],
    review_decision: &str,
    merge_state: &str,
) -> PrBranchProtectionSummary {
    let fallback = |notice: String| PrBranchProtectionSummary {
        available: false,
        fallback_notice: Some(notice),
        ..PrBranchProtectionSummary::default()
    };
    let Ok(doc) = serde_json::from_slice::<Value>(stdout) else {
        return fallback(PR_BRANCH_PROTECTION_FALLBACK_NOTICE.to_string());
    };
    let has_graphql_errors = doc
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errs| !errs.is_empty());
    let Some(pr) = doc
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get("pullRequest"))
        .filter(|v| !v.is_null())
    else {
        return fallback(PR_BRANCH_PROTECTION_FALLBACK_NOTICE.to_string());
    };

    // The latest review of each writer that approves or asks for changes: a
    // comment left after an approval does not take the approval back.
    let latest_reviews = pr
        .get("latestOpinionatedReviews")
        .and_then(|r| r.get("nodes"))
        .and_then(Value::as_array);
    let approving_review_count = latest_reviews
        .map(|nodes| {
            nodes
                .iter()
                .filter(|n| {
                    n.get("state")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case("APPROVED"))
                })
                .count() as u64
        })
        .unwrap_or(0);

    let review_threads = pr.get("reviewThreads");
    let unresolved_threads_truncated = review_threads
        .and_then(|t| t.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let unresolved_thread_count = review_threads
        .and_then(|t| t.get("nodes"))
        .and_then(Value::as_array)
        .map(|nodes| {
            nodes
                .iter()
                .filter(|n| {
                    !n.get("isResolved")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .count() as u64
        })
        .unwrap_or(0);

    let rule = pr
        .get("baseRef")
        .and_then(|b| b.get("branchProtectionRule"))
        .filter(|v| !v.is_null());

    if let Some(rule) = rule {
        let requires_status_checks = rule
            .get("requiresStatusChecks")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let required_checks = if requires_status_checks {
            rule.get("requiredStatusCheckContexts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_gh_title)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let required_approving_review_count = rule
            .get("requiredApprovingReviewCount")
            .and_then(Value::as_u64);
        let requires_code_owner_reviews = rule
            .get("requiresCodeOwnerReviews")
            .and_then(Value::as_bool);
        // GitHub's review decision counts a required code owner review. The merge
        // state does not say why it is BLOCKED, so it is no evidence of a missing one.
        let code_owner_approval_satisfied = (requires_code_owner_reviews == Some(true))
            .then(|| review_decision.eq_ignore_ascii_case("APPROVED"));
        let requires_conversation_resolution = rule
            .get("requiresConversationResolution")
            .and_then(Value::as_bool);

        // Reviews that were not read are not zero approvals.
        let unread = has_graphql_errors || latest_reviews.is_none();
        PrBranchProtectionSummary {
            available: !unread,
            required_checks,
            required_approving_review_count,
            approving_review_count,
            requires_code_owner_reviews,
            code_owner_approval_satisfied,
            requires_conversation_resolution,
            unresolved_thread_count,
            unresolved_threads_truncated,
            fallback_notice: if unread {
                Some(PR_BRANCH_PROTECTION_FALLBACK_NOTICE.to_string())
            } else {
                None
            },
        }
    } else {
        // `branchProtectionRule` is null: either no classic rule exists,
        // repository rulesets are used, or the token lacks permission to read
        // branch protection rules.
        let ruleset_unavailable = has_graphql_errors || merge_state.eq_ignore_ascii_case("BLOCKED");
        PrBranchProtectionSummary {
            available: !ruleset_unavailable,
            required_checks: Vec::new(),
            required_approving_review_count: None,
            approving_review_count,
            requires_code_owner_reviews: None,
            code_owner_approval_satisfied: None,
            requires_conversation_resolution: None,
            unresolved_thread_count,
            unresolved_threads_truncated,
            fallback_notice: if ruleset_unavailable {
                Some(PR_BRANCH_PROTECTION_FALLBACK_NOTICE.to_string())
            } else {
                None
            },
        }
    }
}

/// Fetches read-only branch-protection, review, CODEOWNERS, and unresolved
/// thread counts for `number`. Never fails the caller; returns a fallback
/// summary with `available: false` when GraphQL or ruleset access fails.
pub(crate) fn fetch_pr_branch_protection(
    remote: &GitHubRepoRef,
    number: u64,
    review_decision: &str,
    merge_state: &str,
) -> PrBranchProtectionSummary {
    let query = build_pr_branch_protection_query(number);
    match capture_gh_graphql(remote, &query, Duration::from_secs(20)) {
        Ok(captured) if !captured.stdout.is_empty() => {
            parse_pr_branch_protection_graphql(&captured.stdout, review_decision, merge_state)
        }
        Ok(_) | Err(_) => PrBranchProtectionSummary {
            available: false,
            fallback_notice: Some(PR_BRANCH_PROTECTION_FALLBACK_NOTICE.to_string()),
            ..PrBranchProtectionSummary::default()
        },
    }
}

/// Reads one pull request with `gh pr view`, or via the active non-GitHub
/// [`forge::ForgeProvider`] when the checkout has a GitLab or Bitbucket remote.
pub fn view_pull_request(repo_path: &str, number: u64) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if discover_github_remote(repo_path)?.is_none() {
        if let Some(named) = forge::discover_named_forge_remote(repo_path)? {
            if named.repo.kind != forge::ForgeKind::GitHub {
                return forge::view_non_github_pr(&named.repo, number);
            }
        }
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let number = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_view_leading_args(&number),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    let mut detail = parse_pr_view(&stdout).map_err(CommandError::from)?;
    detail.repository = gh_repo_flag_value(&remote);
    Ok(detail)
}

/// Default check-run name / commit-status context published by Waylode's
/// local-first collision radar PR gate.
pub const DEFAULT_RADAR_CHECK_NAME: &str = "waylode/collision-radar";

/// GitHub API endpoint target for publishing a local-first collision radar
/// result to a pull request commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadarCheckTarget {
    /// GitHub Check Runs API (`POST /repos/{owner}/{repo}/check-runs`).
    /// Requires `checks: write` on `GITHUB_TOKEN` or a GitHub App token.
    CheckRun,
    /// GitHub Commit Statuses API (`POST /repos/{owner}/{repo}/statuses/{sha}`).
    /// Requires `statuses: write` on `GITHUB_TOKEN` or `repo:status` on a local `gh` token.
    CommitStatus,
}

/// Configuration for publishing a `ParallelAgentRadarReport` to GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadarCheckOptions {
    /// Check run name or commit status context (defaults to `waylode/collision-radar`).
    pub name: String,
    /// When true, an incomplete radar scan (`truncated` or `scan_errors`)
    /// publishes a failing conclusion/state instead of neutral/error.
    pub fail_on_incomplete: bool,
    /// Optional details/target URL attached to the check run or commit status.
    pub details_url: Option<String>,
}

impl Default for RadarCheckOptions {
    fn default() -> Self {
        Self {
            name: DEFAULT_RADAR_CHECK_NAME.to_string(),
            fail_on_incomplete: false,
            details_url: None,
        }
    }
}

/// Fully assembled `gh api` request for publishing a collision radar PR check.
/// Built purely so unit tests verify the exact endpoint, argv, and JSON body
/// without making live network calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadarCheckRequest {
    pub endpoint: String,
    pub argv: Vec<String>,
    pub payload: Value,
}

fn is_valid_commit_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

/// Builds the `gh api` endpoint, argv, and JSON body to publish a
/// [`crate::engine::agent_bus::ParallelAgentRadarReport`] as either a GitHub
/// Check Run or Commit Status.
pub fn build_radar_check_request(
    remote: &GitHubRepoRef,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    target: RadarCheckTarget,
    options: &RadarCheckOptions,
) -> Result<RadarCheckRequest, CommandError> {
    let sha = head_sha.trim();
    if !is_valid_commit_sha(sha) {
        return Err(format!("invalid commit SHA for PR check: {head_sha:?}").into());
    }
    let name = if options.name.trim().is_empty() {
        DEFAULT_RADAR_CHECK_NAME
    } else {
        options.name.trim()
    };

    let claim_count = report.claim_conflicts.len();
    let semantic_count = report.semantic_conflicts.len();
    let odb_confirmed = report
        .odb_merge_conflicts
        .iter()
        .filter(|c| c.state == "conflict")
        .count();
    let odb_unknown = report
        .odb_merge_conflicts
        .len()
        .saturating_sub(odb_confirmed);
    let total_conflicts = claim_count + semantic_count + odb_confirmed;
    // An unread code map makes the scan incomplete only where the publisher was
    // told to fail on that; otherwise it is written in the details and holds
    // nothing. The reason itself names local paths, so it is not published.
    let unchecked = report.semantic_unchecked.is_some();
    let unchecked_counts = unchecked
        && (options.fail_on_incomplete
            || report
                .gate_verdict
                .as_ref()
                .is_some_and(|verdict| verdict.fail_on_incomplete));
    let incomplete =
        report.truncated || !report.scan_errors.is_empty() || odb_unknown > 0 || unchecked_counts;

    let (title, summary, check_conclusion, status_state) = if let Some(ref verdict) =
        report.gate_verdict
    {
        let effective_fail_on_incomplete = options.fail_on_incomplete || verdict.fail_on_incomplete;
        let blocking = verdict.blocking_conflicts;
        let advisory = verdict.advisory_conflicts;
        let verdict_incomplete = verdict.incomplete || incomplete;
        let is_failed = matches!(
            verdict.decision,
            crate::engine::agent_bus::RadarGateDecision::Fail
        ) || blocking > 0;
        let is_incomplete = !is_failed
            && (matches!(
                verdict.decision,
                crate::engine::agent_bus::RadarGateDecision::Incomplete
            ) || verdict_incomplete);

        let fail_on_label = if verdict.fail_on.is_empty() {
            "none".to_string()
        } else {
            verdict.fail_on.join(", ")
        };

        let (t, s) = if is_failed {
            (
                format!("Collision radar detected {blocking} blocking conflict(s)"),
                format!(
                    "Blocking parallel-agent collisions for fail-on [{fail_on_label}]: \
                     {blocking} blocking, {advisory} advisory ({odb_confirmed} ODB merge, \
                     {claim_count} claim, {semantic_count} semantic) across {} scanned worktree(s).",
                    report.worktrees_scanned
                ),
            )
        } else if is_incomplete {
            (
                "Collision radar scan was incomplete".to_string(),
                format!(
                    "No blocking conflicts for fail-on [{fail_on_label}] ({advisory} advisory), \
                     but scan was incomplete (truncated={}, scan_errors={}, unknown_odb={odb_unknown}).",
                    report.truncated,
                    report.scan_errors.len()
                ),
            )
        } else if advisory > 0 {
            (
                format!("Collision radar passed ({advisory} advisory conflict(s))"),
                format!(
                    "No blocking collisions for fail-on [{fail_on_label}]; {advisory} advisory \
                     conflict(s) ({odb_confirmed} ODB merge, {claim_count} claim, \
                     {semantic_count} semantic) across {} scanned worktree(s).",
                    report.worktrees_scanned
                ),
            )
        } else {
            (
                "Collision radar clean".to_string(),
                format!(
                    "No claim, semantic, or ODB merge collisions across {} scanned worktree(s).",
                    report.worktrees_scanned
                ),
            )
        };

        let conclusion = if is_failed {
            "failure"
        } else if is_incomplete {
            if effective_fail_on_incomplete {
                "failure"
            } else {
                "neutral"
            }
        } else {
            "success"
        };
        let state = if is_failed {
            "failure"
        } else if is_incomplete {
            if effective_fail_on_incomplete {
                "failure"
            } else {
                "error"
            }
        } else {
            "success"
        };
        (t, s, conclusion, state)
    } else {
        let (t, s) = if total_conflicts > 0 {
            (
                format!("Collision radar detected {total_conflicts} conflict(s)"),
                format!(
                    "Active parallel-agent collisions found: {odb_confirmed} ODB merge, \
                     {claim_count} claim, {semantic_count} semantic across {} scanned worktree(s).",
                    report.worktrees_scanned
                ),
            )
        } else if incomplete {
            (
                "Collision radar scan was incomplete".to_string(),
                format!(
                    "No conflicts found in scanned worktrees, but scan was incomplete \
                     (truncated={}, scan_errors={}, unknown_odb={odb_unknown}).",
                    report.truncated,
                    report.scan_errors.len()
                ),
            )
        } else {
            (
                "Collision radar clean".to_string(),
                format!(
                    "No claim, semantic, or ODB merge collisions across {} scanned worktree(s).",
                    report.worktrees_scanned
                ),
            )
        };
        let conclusion = if total_conflicts > 0 {
            "failure"
        } else if incomplete {
            if options.fail_on_incomplete {
                "failure"
            } else {
                "neutral"
            }
        } else {
            "success"
        };
        let state = if total_conflicts > 0 {
            "failure"
        } else if incomplete {
            if options.fail_on_incomplete {
                "failure"
            } else {
                "error"
            }
        } else {
            "success"
        };
        (t, s, conclusion, state)
    };

    // A passing check must not call unread symbols clean, and says so first so
    // a commit status cut to 140 characters still does.
    let (title, summary) = if !unchecked {
        (title, summary)
    } else if check_conclusion == "success" {
        let advisory = report
            .gate_verdict
            .as_ref()
            .map_or(0, |verdict| verdict.advisory_conflicts);
        let (title_count, found) = if advisory > 0 {
            (
                format!(" ({advisory} advisory conflict(s))"),
                format!(
                    "No blocking claim or ODB merge collisions; {advisory} advisory conflict(s) \
                     ({odb_confirmed} ODB merge, {claim_count} claim)"
                ),
            )
        } else {
            (
                String::new(),
                "No claim or ODB merge collisions".to_string(),
            )
        };
        (
            format!("Collision radar passed{title_count}, symbols not checked"),
            format!(
                "Symbols not checked. {found} across {} scanned worktree(s).",
                report.worktrees_scanned
            ),
        )
    } else {
        (title, format!("Symbols not checked. {summary}"))
    };

    let mut details_lines = Vec::new();
    for conflict in &report.odb_merge_conflicts {
        let a = conflict
            .branch_a
            .as_deref()
            .unwrap_or(conflict.worktree_a.as_str());
        let b = conflict
            .branch_b
            .as_deref()
            .unwrap_or(conflict.worktree_b.as_str());
        if conflict.state == "conflict" {
            details_lines.push(format!(
                "- **ODB conflict**: `{a}` <-> `{b}` ({})",
                conflict.paths.join(", ")
            ));
        } else {
            details_lines.push(format!(
                "- **ODB unknown**: `{a}` <-> `{b}` ({})",
                conflict.reason.as_deref().unwrap_or("unknown")
            ));
        }
    }
    for conflict in &report.claim_conflicts {
        details_lines.push(format!(
            "- **Claim conflict**: `{}` ({}) <-> `{}` ({}) [files: {}; symbols: {}]",
            conflict.agent_a,
            conflict.branch_a,
            conflict.agent_b,
            conflict.branch_b,
            conflict.overlapping_files.join(", "),
            conflict.overlapping_symbols.join(", ")
        ));
    }
    for conflict in &report.semantic_conflicts {
        let a = conflict
            .branch_a
            .as_deref()
            .unwrap_or(conflict.worktree_a.as_str());
        let b = conflict
            .branch_b
            .as_deref()
            .unwrap_or(conflict.worktree_b.as_str());
        details_lines.push(format!(
            "- **Semantic conflict** (`{}`): `{a}` <-> `{b}` ({} direct, {} 1-hop)",
            conflict.relation,
            conflict.direct_dirty_node_overlap,
            conflict.caller_callee_linked_nodes
        ));
    }
    if unchecked {
        details_lines.push(
            "- **Not checked**: symbol-level collisions; a code map could not be read".to_string(),
        );
    }
    for err in &report.scan_errors {
        details_lines.push(format!(
            "- **Scan error** (`{}`): {}",
            err.worktree, err.error
        ));
    }

    let (endpoint, payload) = match target {
        RadarCheckTarget::CheckRun => {
            let mut body = serde_json::json!({
                "name": name,
                "head_sha": sha,
                "status": "completed",
                "conclusion": check_conclusion,
                "output": {
                    "title": title,
                    "summary": summary,
                    "text": details_lines.join("\n"),
                }
            });
            if let Some(url) = options
                .details_url
                .as_deref()
                .filter(|u| !u.trim().is_empty())
            {
                body["details_url"] = Value::String(url.trim().to_string());
            }
            (
                format!("repos/{}/{}/check-runs", remote.owner, remote.name),
                body,
            )
        }
        RadarCheckTarget::CommitStatus => {
            // GitHub Commit Status description has a 140-character limit.
            let description = truncate_chars(&summary, 140);
            let mut body = serde_json::json!({
                "context": name,
                "state": status_state,
                "description": description,
            });
            if let Some(url) = options
                .details_url
                .as_deref()
                .filter(|u| !u.trim().is_empty())
            {
                body["target_url"] = Value::String(url.trim().to_string());
            }
            (
                format!("repos/{}/{}/statuses/{sha}", remote.owner, remote.name),
                body,
            )
        }
    };

    let mut argv = vec![
        "api".to_string(),
        "--method".to_string(),
        "POST".to_string(),
        "-H".to_string(),
        "Accept: application/vnd.github+json".to_string(),
        "-H".to_string(),
        "X-GitHub-Api-Version: 2022-11-28".to_string(),
        endpoint.clone(),
        "--input".to_string(),
        "-".to_string(),
    ];
    argv.extend(api_host_flags(remote));

    Ok(RadarCheckRequest {
        endpoint,
        argv,
        payload,
    })
}

/// Result of publishing a collision radar PR check, including whether the
/// publisher fell back from Check Runs to Commit Statuses (for example on a
/// fork PR token without `checks: write`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadarPublishOutcome {
    pub target: RadarCheckTarget,
    pub endpoint: String,
    pub fallback_from_error: Option<String>,
    pub response: Value,
}

/// Executes a pre-built [`RadarCheckRequest`] via `gh api` from a neutral
/// working directory (`cwd = None`) so it never reads local repository config
/// or requires repository execution trust.
pub fn execute_radar_check_request(request: &RadarCheckRequest) -> Result<Value, CommandError> {
    let stdin_bytes = serde_json::to_vec(&request.payload)
        .map_err(|e| format!("could not serialize radar PR check payload: {e}"))?;
    let refs: Vec<&str> = request.argv.iter().map(String::as_str).collect();
    // Pass `cwd = None` so `gh api` runs from a neutral directory (the volume
    // root under `repository_trust::check_command`) and never reads repository
    // config or requires full repository execution trust.
    let out = capture_command_with_stdin(
        "gh",
        &refs,
        None,
        Duration::from_secs(30),
        &[],
        &stdin_bytes,
    )?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!(
            "gh api {} failed (exit {:?}): {detail}",
            request.endpoint, out.status_code
        )
        .into());
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("could not parse gh api {} response: {e}", request.endpoint).into())
}

/// Publishes a collision radar result to an explicit [`GitHubRepoRef`] via
/// `gh api` (Check Runs or Commit Statuses) without opening any local
/// repository or reading `.git/config`.
pub fn publish_radar_pr_check_for_remote(
    remote: &GitHubRepoRef,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    target: RadarCheckTarget,
    options: &RadarCheckOptions,
) -> Result<Value, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let request = build_radar_check_request(remote, head_sha, report, target, options)?;
    execute_radar_check_request(&request)
}

/// Publishes a collision radar result to an explicit [`GitHubRepoRef`] using
/// Check Runs and automatically falling back to Commit Statuses on restricted
/// tokens (e.g., fork PR tokens without `checks: write`), without opening any
/// local repository or reading `.git/config`.
pub fn publish_radar_pr_check_for_remote_with_fallback(
    remote: &GitHubRepoRef,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    options: &RadarCheckOptions,
) -> Result<RadarPublishOutcome, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    publish_radar_pr_check_with_transport(
        remote,
        head_sha,
        report,
        options,
        execute_radar_check_request,
    )
}

/// Publishes a local-first collision radar result to a GitHub pull request
/// commit via `gh api` (Check Runs or Commit Statuses) without any hosted
/// Waylode server.
pub fn publish_radar_pr_check(
    repo_path: &str,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    target: RadarCheckTarget,
    options: &RadarCheckOptions,
) -> Result<Value, CommandError> {
    let _repo = validate_repo_git_safe(repo_path)?;
    let remote = discover_github_remote_git_safe(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    publish_radar_pr_check_for_remote(&remote, head_sha, report, target, options)
}

/// Pure transport-injected helper that publishes a radar check via Check Runs
/// and falls back to Commit Statuses when Check Runs fails (such as restricted
/// fork PR tokens lacking `checks: write`).
pub fn publish_radar_pr_check_with_transport<F>(
    remote: &GitHubRepoRef,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    options: &RadarCheckOptions,
    mut send: F,
) -> Result<RadarPublishOutcome, CommandError>
where
    F: FnMut(&RadarCheckRequest) -> Result<Value, CommandError>,
{
    let check_req = build_radar_check_request(
        remote,
        head_sha,
        report,
        RadarCheckTarget::CheckRun,
        options,
    )?;
    match send(&check_req) {
        Ok(response) => Ok(RadarPublishOutcome {
            target: RadarCheckTarget::CheckRun,
            endpoint: check_req.endpoint,
            fallback_from_error: None,
            response,
        }),
        Err(check_err) => {
            let check_err_msg = check_err.into_message();
            let status_req = build_radar_check_request(
                remote,
                head_sha,
                report,
                RadarCheckTarget::CommitStatus,
                options,
            )?;
            match send(&status_req) {
                Ok(response) => Ok(RadarPublishOutcome {
                    target: RadarCheckTarget::CommitStatus,
                    endpoint: status_req.endpoint,
                    fallback_from_error: Some(check_err_msg),
                    response,
                }),
                Err(status_err) => Err(format!(
                    "check-run publish failed ({check_err_msg}); commit-status fallback also failed ({})",
                    status_err.into_message()
                )
                .into()),
            }
        }
    }
}

/// Publishes a local-first collision radar result to GitHub using Check Runs,
/// automatically falling back to Commit Statuses when Check Runs is rejected
/// (e.g., fork PR tokens without `checks: write`).
pub fn publish_radar_pr_check_with_fallback(
    repo_path: &str,
    head_sha: &str,
    report: &crate::engine::agent_bus::ParallelAgentRadarReport,
    options: &RadarCheckOptions,
) -> Result<RadarPublishOutcome, CommandError> {
    let _repo = validate_repo_git_safe(repo_path)?;
    let remote = discover_github_remote_git_safe(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    publish_radar_pr_check_for_remote_with_fallback(&remote, head_sha, report, options)
}

/// Cap on inline pull request unified-diff payloads returned to the WebView.
pub const MAX_PR_DIFF_BYTES: usize = 512 * 1024;

/// Cap on one file's section of a pull request diff. Larger than the whole-diff
/// cap, so a file that alone exceeds that one can still be opened.
pub const MAX_PR_FILE_DIFF_BYTES: usize = 1024 * 1024;

/// Files asked for per page of `pulls/{number}/files`, GitHub's own maximum.
pub const PR_FILES_PER_PAGE: usize = 100;

/// GitHub lists at most 3000 files of a pull request, so no page follows this.
pub const MAX_PR_FILES_PAGE: u32 = 30;

/// Unified diff payload for one pull request (`gh pr diff`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDiff {
    pub number: u64,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
    /// The pull request's head, asked for after the patch; empty when it could
    /// not be read. `gh pr diff` answers for whatever the head is at that
    /// moment and never names it, so this is what tells a reader holding an
    /// older detail that these line numbers belong to another commit.
    #[serde(default)]
    pub head_oid: String,
}

/// One changed file as `pulls/{number}/files` or `compare/{base}...{head}` lists it.
/// GitHub leaves `patch` out for binary files and large diffs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileEntry {
    /// Git blob SHA of the file revision, used for content-hash viewed tracking
    /// and on-demand blob loading when GitHub omits the inline patch.
    #[serde(default)]
    pub sha: String,
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub patch: Option<String>,
}

/// Cap on decoded remote file content returned for hunk context expansion or
/// missing-patch inspection (2 MiB).
pub const MAX_PR_FILE_CONTENT_BYTES: usize = 2 * 1024 * 1024;

/// Commits requested per page of `pulls/{number}/commits` (GitHub REST max).
pub const PR_COMMITS_PER_PAGE: usize = 100;

/// One commit in a pull request, used for single-commit and incremental-range filtering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCommit {
    pub sha: String,
    pub short_sha: String,
    pub message_subject: String,
    pub author_name: String,
    pub author_login: String,
    pub authored_at: String,
    pub parents: Vec<String>,
}

/// Commits of a pull request returned by `pulls/{number}/commits`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCommitsReport {
    pub number: u64,
    pub commits: Vec<PullRequestCommit>,
    /// True when GitHub returned a full page (more commits may exist past the cap).
    pub truncated: bool,
}

/// Result of `compare/{base}...{head}` for single-commit or incremental PR range review.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCompare {
    pub base_sha: String,
    pub head_sha: String,
    pub total_commits: u64,
    pub ahead_by: u64,
    pub behind_by: u64,
    pub files: Vec<PullRequestFileEntry>,
    /// True when GitHub capped the compare file list (REST compare caps at 300 files).
    pub truncated: bool,
}

/// Decoded remote file content from GitHub's `contents/{path}` or `git/blobs/{sha}`
/// API, used for on-demand hunk context expansion and missing-patch inspection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileContent {
    pub path: String,
    pub ref_name: String,
    pub sha: String,
    pub content: String,
    pub size: usize,
    pub truncated: bool,
    pub is_binary: bool,
}

/// Validates a commit SHA or git ref segment before embedding it in a GitHub REST
/// endpoint so control characters, whitespace, `..`, or flag-shaped values are rejected.
fn validate_github_ref_segment(raw: &str, label: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CommandError::from(format!("Invalid {label}")));
    }
    Ok(trimmed.to_string())
}

/// Percent-encodes each path segment for `repos/{owner}/{repo}/contents/{path}`
/// while preserving `/` separators and rejecting traversal or control characters.
fn encode_github_path_segments(path: &str) -> Result<String, CommandError> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(|c| c.is_control()) {
        return Err(CommandError::from("Invalid file path"));
    }
    let mut encoded_segments = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CommandError::from("Invalid file path"));
        }
        let mut out = String::with_capacity(segment.len());
        for byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
                out.push(*byte as char);
            } else {
                out.push_str(&format!("%{:02X}", byte));
            }
        }
        encoded_segments.push(out);
    }
    Ok(encoded_segments.join("/"))
}

/// REST endpoint for one page of a pull request's commits.
pub fn pr_commits_endpoint(remote: &GitHubRepoRef, number: u64, page: u32) -> String {
    format!(
        "repos/{}/{}/pulls/{number}/commits?per_page={PR_COMMITS_PER_PAGE}&page={page}",
        remote.owner, remote.name
    )
}

#[derive(Debug, Deserialize)]
struct GhPrCommitAuthor {
    #[serde(default)]
    name: String,
    #[serde(default)]
    date: String,
}

#[derive(Debug, Deserialize)]
struct GhPrCommitDetail {
    #[serde(default)]
    message: String,
    author: Option<GhPrCommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GhPrCommitLogin {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GhPrCommitParent {
    #[serde(default)]
    sha: String,
}

#[derive(Debug, Deserialize)]
struct GhPrCommitEntry {
    #[serde(default)]
    sha: String,
    commit: Option<GhPrCommitDetail>,
    author: Option<GhPrCommitLogin>,
    #[serde(default)]
    parents: Vec<GhPrCommitParent>,
}

/// Parses a `pulls/{number}/commits` REST JSON payload.
pub fn parse_pr_commits(number: u64, raw: &[u8]) -> Result<PullRequestCommitsReport, String> {
    let entries: Vec<GhPrCommitEntry> = serde_json::from_slice(raw)
        .map_err(|e| format!("could not parse pull request commits: {e}"))?;
    let truncated = entries.len() >= PR_COMMITS_PER_PAGE;
    let commits = entries
        .into_iter()
        .filter(|entry| !entry.sha.is_empty())
        .map(|entry| {
            let short_sha = entry.sha.chars().take(7).collect();
            let message_subject = entry
                .commit
                .as_ref()
                .and_then(|c| c.message.lines().next())
                .unwrap_or("")
                .trim()
                .to_string();
            let author_name = entry
                .commit
                .as_ref()
                .and_then(|c| c.author.as_ref())
                .map(|a| a.name.clone())
                .unwrap_or_default();
            let authored_at = entry
                .commit
                .as_ref()
                .and_then(|c| c.author.as_ref())
                .map(|a| a.date.clone())
                .unwrap_or_default();
            let author_login = entry.author.map(|a| a.login).unwrap_or_default();
            let parents = entry
                .parents
                .into_iter()
                .map(|p| p.sha)
                .filter(|sha| !sha.is_empty())
                .collect();
            PullRequestCommit {
                sha: entry.sha,
                short_sha,
                message_subject,
                author_name,
                author_login,
                authored_at,
                parents,
            }
        })
        .collect();
    Ok(PullRequestCommitsReport {
        number,
        commits,
        truncated,
    })
}

/// Reads a pull request's commit list via `gh api`. Read-only.
pub fn fetch_pull_request_commits(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestCommitsReport, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let out = capture_gh_api(
        &remote,
        &pr_commits_endpoint(&remote, number, 1),
        Duration::from_secs(30),
    )?;
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    parse_pr_commits(number, &out.stdout).map_err(CommandError::from)
}

/// REST endpoint for comparing two commits/refs (`compare/{base}...{head}`).
pub fn pr_compare_endpoint(remote: &GitHubRepoRef, base: &str, head: &str) -> String {
    format!(
        "repos/{}/{}/compare/{base}...{head}",
        remote.owner, remote.name
    )
}

#[derive(Debug, Deserialize)]
struct GhCompareResponse {
    #[serde(default)]
    total_commits: u64,
    #[serde(default)]
    ahead_by: u64,
    #[serde(default)]
    behind_by: u64,
    #[serde(default)]
    files: Vec<PullRequestFileEntry>,
}

/// Parses a GitHub `compare/{base}...{head}` REST JSON payload.
pub fn parse_pr_compare(base: &str, head: &str, raw: &[u8]) -> Result<PullRequestCompare, String> {
    let parsed: GhCompareResponse = serde_json::from_slice(raw)
        .map_err(|e| format!("could not parse commit comparison: {e}"))?;
    // GitHub's REST compare endpoint caps `files` at 300 entries.
    let truncated = parsed.files.len() >= 300;
    Ok(PullRequestCompare {
        base_sha: base.to_string(),
        head_sha: head.to_string(),
        total_commits: parsed.total_commits,
        ahead_by: parsed.ahead_by,
        behind_by: parsed.behind_by,
        files: parsed.files,
        truncated,
    })
}

/// Compares two commits or refs on GitHub via `gh api repos/{owner}/{repo}/compare/{base}...{head}`.
pub fn fetch_pull_request_compare(
    repo_path: &str,
    base: &str,
    head: &str,
) -> Result<PullRequestCompare, CommandError> {
    let base_clean = validate_github_ref_segment(base, "base ref")?;
    let head_clean = validate_github_ref_segment(head, "head ref")?;
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let out = capture_gh_api(
        &remote,
        &pr_compare_endpoint(&remote, &base_clean, &head_clean),
        Duration::from_secs(45),
    )?;
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    parse_pr_compare(&base_clean, &head_clean, &out.stdout).map_err(CommandError::from)
}

/// REST endpoint for fetching a file's content at a specific ref/commit.
pub fn pr_file_content_endpoint(
    remote: &GitHubRepoRef,
    path: &str,
    ref_name: &str,
) -> Result<String, CommandError> {
    let encoded_path = encode_github_path_segments(path)?;
    let clean_ref = validate_github_ref_segment(ref_name, "ref")?;
    Ok(format!(
        "repos/{}/{}/contents/{encoded_path}?ref={clean_ref}",
        remote.owner, remote.name
    ))
}

/// REST endpoint for fetching a raw git blob by SHA (handles files > 1 MiB where
/// the `contents` endpoint omits inline base64 content).
pub fn pr_git_blob_endpoint(remote: &GitHubRepoRef, sha: &str) -> Result<String, CommandError> {
    let clean_sha = validate_github_ref_segment(sha, "blob sha")?;
    if !clean_sha.bytes().all(|b| b.is_ascii_hexdigit()) || !(7..=64).contains(&clean_sha.len()) {
        return Err(CommandError::from("Invalid blob sha"));
    }
    Ok(format!(
        "repos/{}/{}/git/blobs/{clean_sha}",
        remote.owner, remote.name
    ))
}

#[derive(Debug, Deserialize)]
struct GhContentPayload {
    #[serde(default)]
    sha: String,
    #[serde(default)]
    size: usize,
    #[serde(default)]
    encoding: String,
    #[serde(default)]
    content: Option<String>,
}

/// Decodes GitHub's line-wrapped base64 payload (which inserts `\n` every 60 chars).
fn decode_github_base64(encoded: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let compact: String = encoded
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| format!("could not decode base64 file content: {e}"))
}

/// Parses a GitHub `contents/{path}` or `git/blobs/{sha}` JSON response into a
/// bounded, binary-aware [`PullRequestFileContent`].
pub fn parse_pr_file_content(
    path: &str,
    ref_name: &str,
    raw: &[u8],
) -> Result<PullRequestFileContent, String> {
    let payload: GhContentPayload = serde_json::from_slice(raw)
        .map_err(|e| format!("could not parse remote file content: {e}"))?;
    let bytes = match (payload.encoding.as_str(), payload.content.as_deref()) {
        ("base64", Some(encoded)) => decode_github_base64(encoded)?,
        // Over 1 MB the `contents` answer says "none" and carries empty text.
        (encoding, Some(plain)) if encoding != "none" => plain.as_bytes().to_vec(),
        _ => {
            return Err(
                "GitHub omitted inline content for this file (try loading via git blob SHA)."
                    .to_string(),
            )
        }
    };
    let size = payload.size.max(bytes.len());
    // Detect binary blobs by scanning the first 8 KiB for NUL bytes, matching git.
    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return Ok(PullRequestFileContent {
            path: path.to_string(),
            ref_name: ref_name.to_string(),
            sha: payload.sha,
            content: String::new(),
            size,
            truncated: false,
            is_binary: true,
        });
    }
    let truncated = bytes.len() > MAX_PR_FILE_CONTENT_BYTES;
    let slice = if truncated {
        &bytes[..MAX_PR_FILE_CONTENT_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    let bounded = if truncated {
        cut_at_line(&text, MAX_PR_FILE_CONTENT_BYTES).to_string()
    } else {
        text.into_owned()
    };
    Ok(PullRequestFileContent {
        path: path.to_string(),
        ref_name: ref_name.to_string(),
        sha: payload.sha,
        content: bounded,
        size,
        truncated,
        is_binary: false,
    })
}

/// Fetches a remote file's content at `ref_name` (or directly via `blob_sha` when
/// supplied and preferred/fallback) via host-pinned `gh api`. Read-only.
pub fn fetch_pull_request_file_content(
    repo_path: &str,
    path: &str,
    ref_name: &str,
    blob_sha: Option<&str>,
) -> Result<PullRequestFileContent, CommandError> {
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    if let Some(sha) = blob_sha.map(str::trim).filter(|s| !s.is_empty()) {
        let endpoint = pr_git_blob_endpoint(&remote, sha)?;
        let out = capture_gh_api(&remote, &endpoint, Duration::from_secs(45))?;
        if out.success {
            return parse_pr_file_content(path, ref_name, &out.stdout).map_err(CommandError::from);
        }
        // Fall through to contents endpoint if blob lookup fails for any reason.
    }
    let endpoint = pr_file_content_endpoint(&remote, path, ref_name)?;
    let out = capture_gh_api(&remote, &endpoint, Duration::from_secs(45))?;
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    parse_pr_file_content(path, ref_name, &out.stdout).map_err(CommandError::from)
}

/// One page of a pull request's changed files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFilesPage {
    pub number: u64,
    pub page: u32,
    pub has_more: bool,
    pub files: Vec<PullRequestFileEntry>,
}

/// One file's section of a pull request's unified diff. `found` is false when
/// the diff has no section for that name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileDiff {
    pub number: u64,
    pub file_path: String,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub found: bool,
}

/// REST endpoint of one page of a pull request's changed files.
pub fn pr_files_endpoint(remote: &GitHubRepoRef, number: u64, page: u32) -> String {
    format!(
        "repos/{}/{}/pulls/{number}/files?per_page={PR_FILES_PER_PAGE}&page={page}",
        remote.owner, remote.name
    )
}

/// Parses one page of `pulls/{number}/files`. A full page means another one
/// may follow, up to the last page GitHub serves.
pub fn parse_pr_files_page(
    number: u64,
    page: u32,
    raw: &[u8],
) -> Result<PullRequestFilesPage, String> {
    let files: Vec<PullRequestFileEntry> = serde_json::from_slice(raw)
        .map_err(|e| format!("could not parse the pull request's file list: {e}"))?;
    Ok(PullRequestFilesPage {
        number,
        page,
        has_more: files.len() >= PR_FILES_PER_PAGE && page < MAX_PR_FILES_PAGE,
        files,
    })
}

/// Reads one page of a pull request's changed files via `gh api`. Read-only.
pub fn fetch_pull_request_files(
    repo_path: &str,
    number: u64,
    page: u32,
) -> Result<PullRequestFilesPage, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    if !(1..=MAX_PR_FILES_PAGE).contains(&page) {
        return Err("Invalid pull request files page".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let out = capture_gh_api(
        &remote,
        &pr_files_endpoint(&remote, number, page),
        Duration::from_secs(45),
    )?;
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    parse_pr_files_page(number, page, &out.stdout).map_err(CommandError::from)
}

/// Whether a name from a diff header, C-quoted or plain, is `path` under
/// `prefix`.
fn diff_name_is(raw: &str, prefix: &str, path: &str) -> bool {
    let is_path = |name: &str| name.strip_prefix(prefix) == Some(path);
    if raw.starts_with('"') {
        crate::engine::git_reader::unquote_c_style(raw).is_some_and(|name| is_path(&name))
    } else {
        is_path(raw)
    }
}

/// Whether one `diff --git` section is about `path`, by its new name. The
/// header separates two unquoted names with a space either may contain, so it
/// is read only as the same name twice; a rename or copy names its target on
/// a line of its own.
fn diff_section_is_for(section: &str, path: &str) -> bool {
    let mut lines = section.lines();
    let names = lines
        .next()
        .and_then(|line| line.strip_prefix("diff --git "))
        .unwrap_or("");
    let mid = names.len() / 2;
    if names.as_bytes().get(mid) == Some(&b' ') {
        let (old, new) = (&names[..mid], &names[mid + 1..]);
        if diff_name_is(old, "a/", path) && diff_name_is(new, "b/", path) {
            return true;
        }
    }
    lines
        .take_while(|line| !line.starts_with("@@ "))
        .filter_map(|line| {
            line.strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("copy to "))
        })
        .any(|name| diff_name_is(name, "", path))
}

/// The part of a whole pull request diff that is about `path`, bounded at
/// `max_bytes` on a line boundary. A file that changed type has two sections
/// (a deletion and an addition), so every match is kept.
pub fn extract_pr_file_diff(
    number: u64,
    raw: &str,
    path: &str,
    max_bytes: usize,
) -> PullRequestFileDiff {
    const HEADER: &str = "diff --git ";
    // A line of file content always starts with ' ', '+', '-' or '\\', so the
    // header text at the start of a line is always a header.
    let mut starts: Vec<usize> = Vec::new();
    if raw.starts_with(HEADER) {
        starts.push(0);
    }
    starts.extend(
        raw.match_indices("\ndiff --git ")
            .map(|(newline, _)| newline + 1),
    );
    let section: String = starts
        .iter()
        .enumerate()
        .map(|(i, &start)| &raw[start..starts.get(i + 1).copied().unwrap_or(raw.len())])
        .filter(|section| diff_section_is_for(section, path))
        .collect();
    let patch = cut_at_line(&section, max_bytes);
    PullRequestFileDiff {
        number,
        file_path: path.to_string(),
        patch: patch.to_string(),
        truncated: patch.len() < section.len(),
        total_bytes: section.len(),
        found: !section.is_empty(),
    }
}

/// Reads one file's diff out of `gh pr diff`, for a file whose patch the file
/// list left out. `file_path` only selects a section; it is never opened or
/// passed to a process. Read-only.
pub fn fetch_pull_request_file_diff(
    repo_path: &str,
    number: u64,
    file_path: &str,
) -> Result<PullRequestFileDiff, CommandError> {
    if file_path.is_empty() {
        return Err("File path must not be empty".into());
    }
    let raw = read_pull_request_diff(repo_path, number)?;
    Ok(extract_pr_file_diff(
        number,
        &raw,
        file_path,
        MAX_PR_FILE_DIFF_BYTES,
    ))
}

/// Pure argv builder for `gh pr diff <number> --color=never`.
pub fn pr_diff_leading_args(number: &str) -> [&str; 4] {
    ["pr", "diff", number, "--color=never"]
}

/// `raw`, or its start cut at a line boundary when it is over `max_bytes`.
fn cut_at_line(raw: &str, max_bytes: usize) -> &str {
    if raw.len() <= max_bytes {
        return raw;
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    &raw[..line_cut]
}

/// Parses and safely bounds raw `gh pr diff` output on a UTF-8 line boundary.
pub fn parse_pr_diff(number: u64, raw: &str) -> PullRequestDiff {
    let patch = cut_at_line(raw, MAX_PR_DIFF_BYTES);
    PullRequestDiff {
        number,
        patch: patch.to_string(),
        truncated: patch.len() < raw.len(),
        total_bytes: raw.len(),
        head_oid: String::new(),
    }
}

#[derive(Debug, Deserialize)]
struct GhPullRequestHead {
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
}

/// The `gh pr view` arguments for a pull request's current head alone.
fn pr_head_leading_args(number: &str) -> Vec<&str> {
    vec!["pr", "view", number, "--json", "headRefOid"]
}

/// The head oid in `gh pr view --json headRefOid` output; empty for anything
/// that is not one.
fn parse_pr_head_oid(stdout: &[u8]) -> String {
    serde_json::from_slice::<GhPullRequestHead>(stdout)
        .map(|head| head.head_ref_oid)
        .ok()
        .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_default()
}

/// Fetches the unified diff for one pull request via `gh pr diff`, or via the
/// active non-GitHub [`forge::ForgeProvider`] for GitLab/Bitbucket remotes.
pub fn fetch_pull_request_diff(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    if discover_github_remote(repo_path)?.is_none() {
        if let Some(named) = forge::discover_named_forge_remote(repo_path)? {
            if named.repo.kind != forge::ForgeKind::GitHub {
                return forge::fetch_non_github_pr_diff(&named.repo, number);
            }
        }
    }
    let mut diff = parse_pr_diff(number, &read_pull_request_diff(repo_path, number)?);
    // After the patch, never before: a push between the two then shows as a
    // newer head here, not as an old head vouching for a newer patch. It can
    // still be newer than the patch, so it proves the patch only together with
    // an equal head read before it: the caller's, which asks again otherwise.
    // Losing this read costs the check, not the diff.
    diff.head_oid = match read_pull_request_head(repo_path, number) {
        Ok(oid) => oid,
        Err(err) => {
            log::warn!(
                target: "github",
                "pull request {number}: the head behind its diff could not be read: {}",
                err.message()
            );
            String::new()
        }
    };
    Ok(diff)
}

/// The head commit of one pull request as it is now; empty when gh gave none.
fn read_pull_request_head(repo_path: &str, number: u64) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    read_head_of(&repo, &remote, number)
}

/// [`read_pull_request_head`] in a repository already chosen.
fn read_head_of(repo: &Path, remote: &GitHubRepoRef, number: u64) -> Result<String, CommandError> {
    let stdout = run_gh(
        remote,
        &pr_head_leading_args(&number.to_string()),
        Duration::from_secs(20),
        Some(repo),
    )?;
    Ok(parse_pr_head_oid(&stdout))
}

/// The whole `gh pr diff` output, bounded only by the process output cap.
fn read_pull_request_diff(repo_path: &str, number: u64) -> Result<String, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let num_str = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_diff_leading_args(&num_str),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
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

impl PrMergeMethod {
    /// The `gh pr merge` flag for this method.
    fn gh_flag(self) -> &'static str {
        match self {
            Self::Merge => "--merge",
            Self::Squash => "--squash",
            Self::Rebase => "--rebase",
        }
    }
}

/// Side of a pull-request diff an inline review comment attaches to (`left` for
/// deletions, `right` for additions and context lines). Serialized as `LEFT` /
/// `RIGHT` in the GitHub REST Pull Request Reviews API payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrReviewCommentSide {
    Left,
    Right,
}

impl PrReviewCommentSide {
    fn as_github_str(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }
}

/// One line- or range-anchored inline comment submitted with a pull-request
/// review via `gh api repos/{owner}/{repo}/pulls/{number}/reviews`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewComment {
    pub path: String,
    pub line: u32,
    pub side: PrReviewCommentSide,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<PrReviewCommentSide>,
}

/// An outward-facing pull-request action. Every variant but
/// [`PrAction::SetFileViewed`] publishes something on GitHub, so the frontend
/// confirms each one before sending it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrAction {
    /// Opens a pull request from `head` (or the current branch when omitted).
    /// `--head` is always passed, which makes gh skip its push-or-fork prompt:
    /// this never pushes.
    Create {
        title: String,
        body: String,
        base: String,
        draft: bool,
        /// Explicit caller override to bypass a blocked local preflight gate.
        /// Defaults to `false` (fail closed).
        #[serde(default)]
        override_preflight: bool,
        /// Optional justification recorded when `override_preflight` is true.
        #[serde(default)]
        override_reason: Option<String>,
        /// The local branch it opens from, checked out or not; the checked-out
        /// branch when absent. [`resolve_create_head`] turns it into `owner:branch`
        /// where GitHub needs that.
        #[serde(default)]
        head: Option<String>,
        /// The remote `head` is pushed to just before this, as the person
        /// confirmed; `--head` then names the branch there. Absent when nothing
        /// is pushed.
        #[serde(default)]
        head_remote: Option<String>,
        /// Optional reviewer logins or `org/team` handles (`--reviewer`).
        #[serde(default)]
        reviewers: Vec<String>,
        /// Optional label names (`--label`).
        #[serde(default)]
        labels: Vec<String>,
        /// Optional assignee logins (`--assignee`).
        #[serde(default)]
        assignees: Vec<String>,
    },
    Review {
        number: u64,
        verdict: PrReviewVerdict,
        body: String,
        /// Head commit SHA the inline comments were anchored against. Pinned so
        /// GitHub rejects stale diffs rather than attaching to an unseen head.
        #[serde(default)]
        commit_id: Option<String>,
        /// Line- or range-anchored inline comments published atomically with
        /// the review via `gh api` when non-empty.
        #[serde(default)]
        comments: Vec<PrReviewComment>,
    },
    /// Merges only if the head is still `head_oid` (`--match-head-commit`).
    Merge {
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: String,
        /// Explicit caller override to bypass a blocked local preflight
        /// (conflict, stale head, failing CI, or failed `ci_local`). Defaults to `false` (fail closed).
        #[serde(default)]
        override_preflight: bool,
        /// Optional justification recorded when `override_preflight` is true.
        #[serde(default)]
        override_reason: Option<String>,
    },
    /// Posts a standalone discussion comment on the pull request (`gh pr comment`).
    Comment {
        number: u64,
        body: String,
    },
    /// Toggles one Markdown task-list checkbox in the pull request description
    /// after re-fetching the body: one that is no longer `expected_body` is
    /// refused rather than overwritten.
    ToggleChecklistItem {
        number: u64,
        item_index: usize,
        expected_checked: bool,
        expected_body: String,
        item_label: String,
    },
    /// Replies to an existing review thread. `number` names the pull request
    /// the reader was looking at; GitHub finds the thread by `thread_id` alone.
    ReplyThread {
        number: u64,
        thread_id: String,
        body: String,
    },
    /// Resolves (`resolved: true`) or reopens a review thread.
    ResolveThread {
        number: u64,
        thread_id: String,
        resolved: bool,
    },
    /// Takes a pull request out of draft, or back into it with `undo`.
    Ready {
        number: u64,
        #[serde(default)]
        undo: bool,
    },
    /// Changes the title, description or base branch: only the fields that are
    /// set. A description goes with the `expected_body` it was edited from, and
    /// is refused when GitHub no longer has that one.
    Edit {
        number: u64,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        expected_body: Option<String>,
        #[serde(default)]
        base: Option<String>,
    },
    /// Closes without merging. The branch is always kept.
    Close {
        number: u64,
    },
    Reopen {
        number: u64,
    },
    /// Brings the head branch up to its base on GitHub, with a merge commit or
    /// with `rebase`, which rewrites the head branch.
    UpdateBranch {
        number: u64,
        #[serde(default)]
        rebase: bool,
    },
    /// Turns GitHub auto-merge on (`gh pr merge <n> --auto`) for the head the
    /// reader saw. gh merges at once when GitHub's requirements are already
    /// met, so this passes the same preflight gate as [`PrAction::Merge`], and
    /// only where the repository's [`PrGatePolicy`] allows it. It has no
    /// `delete_branch`: gh ignores `--delete-branch` together with `--auto`.
    EnableAutoMerge {
        number: u64,
        method: PrMergeMethod,
        head_oid: String,
        #[serde(default)]
        override_preflight: bool,
        #[serde(default)]
        override_reason: Option<String>,
    },
    /// Turns GitHub auto-merge off again (`gh pr merge <n> --disable-auto`).
    DisableAutoMerge {
        number: u64,
    },
    /// Sets the reader's own "Viewed" mark on one changed file. Only they see
    /// it. GitHub finds the pull request by `pull_request_id` alone.
    SetFileViewed {
        number: u64,
        pull_request_id: String,
        path: String,
        viewed: bool,
    },
}

const REPLY_THREAD_MUTATION: &str = "mutation($threadId: ID!, $body: String!) { addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $threadId, body: $body}) { comment { id } } }";
const RESOLVE_THREAD_MUTATION: &str = "mutation($threadId: ID!) { resolveReviewThread(input: {threadId: $threadId}) { thread { id } } }";
const UNRESOLVE_THREAD_MUTATION: &str = "mutation($threadId: ID!) { unresolveReviewThread(input: {threadId: $threadId}) { thread { id } } }";
const MARK_FILE_VIEWED_MUTATION: &str = "mutation($pullRequestId: ID!, $path: String!) { markFileAsViewed(input: {pullRequestId: $pullRequestId, path: $path}) { pullRequest { id } } }";
const UNMARK_FILE_VIEWED_MUTATION: &str = "mutation($pullRequestId: ID!, $path: String!) { unmarkFileAsViewed(input: {pullRequestId: $pullRequestId, path: $path}) { pullRequest { id } } }";

/// One inline review comment: in a review on the timeline, or in a review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub body_truncated: bool,
    pub path: String,
    pub line: Option<u64>,
    pub created_at: String,
    pub url: String,
}

/// One chronological entry in a pull request's GraphQL conversation timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelineItem {
    pub id: String,
    /// `"issue_comment"` or `"review"`.
    pub kind: String,
    pub author: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub url: String,
    /// GitHub's OWNER / MEMBER / COLLABORATOR / CONTRIBUTOR / NONE; empty for a review.
    pub author_association: String,
    /// A comment changed after it was written. Always false for a review.
    pub edited: bool,
    /// Why GitHub hides the comment (`outdated`, `spam`), `hidden` when it
    /// gives no reason, and empty when it does not hide it.
    pub minimized_reason: String,
    /// Review verdict (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`); empty for issue comments.
    pub state: String,
    /// Inline review comments belonging to this review; empty for issue comments.
    pub review_comments: Vec<PullRequestReviewComment>,
    /// True when the review carried more inline comments than the per-review fetch cap.
    pub review_comments_truncated: bool,
}

/// One page of a pull request's GraphQL conversation timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelinePage {
    pub number: u64,
    pub items: Vec<PullRequestTimelineItem>,
    pub total_count: u64,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

const DEFAULT_PR_TIMELINE_PAGE_SIZE: u32 = 25;
const MAX_PR_TIMELINE_PAGE_SIZE: u32 = 50;
const MAX_PR_TIMELINE_CURSOR_BYTES: usize = 256;
const PR_REVIEW_COMMENTS_PER_REVIEW: u32 = 20;

/// Builds the GraphQL query for one page of a pull request's conversation
/// timeline (`IssueComment` and `PullRequestReview` nodes, with nested inline
/// review comments). `owner` and `name` are bound by [`gh_graphql_args`].
pub fn pr_timeline_graphql_query(
    number: u64,
    page_size: Option<u32>,
    after: Option<&str>,
) -> Result<String, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let first = page_size
        .unwrap_or(DEFAULT_PR_TIMELINE_PAGE_SIZE)
        .clamp(1, MAX_PR_TIMELINE_PAGE_SIZE);
    let after_clause = match after.map(str::trim).filter(|c| !c.is_empty()) {
        Some(cursor) => {
            if cursor.len() > MAX_PR_TIMELINE_CURSOR_BYTES {
                return Err("Timeline cursor is too long".into());
            }
            if cursor.chars().any(char::is_control) {
                return Err("Timeline cursor must not contain control characters".into());
            }
            let escaped = serde_json::to_string(cursor)
                .map_err(|e| format!("could not encode timeline cursor: {e}"))?;
            format!(", after: {escaped}")
        }
        None => String::new(),
    };
    Ok(format!(
        r#"query($owner: String!, $name: String!) {{
repository(owner: $owner, name: $name) {{
  pullRequest(number: {number}) {{
    timelineItems(first: {first}{after_clause}, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW]) {{
      totalCount
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        __typename
        ... on IssueComment {{
          id
          author {{ login }}
          authorAssociation
          body
          createdAt
          lastEditedAt
          isMinimized
          minimizedReason
          url
        }}
        ... on PullRequestReview {{
          id
          author {{ login }}
          body
          state
          submittedAt
          createdAt
          url
          comments(first: {PR_REVIEW_COMMENTS_PER_REVIEW}) {{
            pageInfo {{ hasNextPage }}
            nodes {{
              id
              author {{ login }}
              body
              path
              line
              originalLine
              createdAt
              url
            }}
          }}
        }}
      }}
    }}
  }}
}}
}}"#
    ))
}

/// The `pullRequest` object of a `gh api graphql` response. GraphQL errors and
/// a pull request that is not there are errors; `what` names what was read.
fn graphql_pull_request(number: u64, stdout: &str, what: &str) -> Result<Value, CommandError> {
    let mut root: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("could not parse pull-request {what}: {e}"))?;
    if let Some(errors) = root.get("errors").and_then(Value::as_array) {
        let messages: Vec<&str> = errors
            .iter()
            .filter_map(|e| e.get("message").and_then(Value::as_str))
            .collect();
        if !messages.is_empty() {
            return Err(bounded_error(messages.join("; ")).into());
        }
    }
    root.pointer_mut("/data/repository/pullRequest")
        .map(Value::take)
        .filter(|v| !v.is_null())
        .ok_or_else(|| format!("Pull request #{number} was not found").into())
}

/// The string at `key`, or an empty one.
fn graphql_text(node: &Value, key: &str) -> String {
    node.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Why GitHub hides a comment, empty when it does not.
fn minimized_reason(node: &Value) -> String {
    if node.get("isMinimized").and_then(Value::as_bool) != Some(true) {
        return String::new();
    }
    let reason = sanitize_gh_title(&graphql_text(node, "minimizedReason")).to_ascii_lowercase();
    if reason.is_empty() {
        "hidden".to_string()
    } else {
        reason
    }
}

/// One `PullRequestReviewComment` node, anchored to the line it was written on
/// when the diff has moved past it.
fn parse_review_comment_node(node: &Value) -> PullRequestReviewComment {
    let (body, body_truncated) =
        cap_gh_body(node.get("body").and_then(Value::as_str).unwrap_or_default());
    PullRequestReviewComment {
        id: graphql_text(node, "id"),
        author: node
            .get("author")
            .map(|a| graphql_text(a, "login"))
            .unwrap_or_default(),
        body,
        body_truncated,
        path: graphql_text(node, "path"),
        line: node
            .get("line")
            .and_then(Value::as_u64)
            .or_else(|| node.get("originalLine").and_then(Value::as_u64)),
        created_at: graphql_text(node, "createdAt"),
        url: graphql_text(node, "url"),
    }
}

/// Parses one `gh api graphql` response for [`pr_timeline_graphql_query`].
pub fn parse_pr_timeline_response(
    number: u64,
    stdout: &str,
) -> Result<PullRequestTimelinePage, CommandError> {
    let pr = graphql_pull_request(number, stdout, "timeline")?;
    let timeline = pr
        .get("timelineItems")
        // Refused is null, not absent; neither is an empty conversation.
        .filter(|section| section.is_object())
        .ok_or_else(|| "Pull request timeline response was missing timelineItems".to_string())?;
    let total_count = timeline
        .get("totalCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let page_info = timeline.get("pageInfo");
    let has_next_page = page_info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let end_cursor = page_info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut items = Vec::new();
    if let Some(nodes) = timeline.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            if node.is_null() {
                continue;
            }
            let typename = node
                .get("__typename")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = node
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let author = node
                .get("author")
                .and_then(|a| a.get("login"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let url = node
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let (body, body_truncated) =
                cap_gh_body(node.get("body").and_then(Value::as_str).unwrap_or_default());

            match typename {
                "IssueComment" => {
                    let created_at = node
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    items.push(PullRequestTimelineItem {
                        id,
                        kind: "issue_comment".to_string(),
                        author,
                        body,
                        body_truncated,
                        created_at,
                        url,
                        author_association: graphql_text(node, "authorAssociation"),
                        edited: !graphql_text(node, "lastEditedAt").is_empty(),
                        minimized_reason: minimized_reason(node),
                        state: String::new(),
                        review_comments: Vec::new(),
                        review_comments_truncated: false,
                    });
                }
                "PullRequestReview" => {
                    let state = node
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let created_at = node
                        .get("submittedAt")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| node.get("createdAt").and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_string();
                    let comments_conn = node.get("comments");
                    let review_comments_truncated = comments_conn
                        .and_then(|c| c.get("pageInfo"))
                        .and_then(|p| p.get("hasNextPage"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mut review_comments = Vec::new();
                    if let Some(comment_nodes) = comments_conn
                        .and_then(|c| c.get("nodes"))
                        .and_then(Value::as_array)
                    {
                        for cn in comment_nodes {
                            if cn.is_null() {
                                continue;
                            }
                            review_comments.push(parse_review_comment_node(cn));
                        }
                    }
                    items.push(PullRequestTimelineItem {
                        id,
                        kind: "review".to_string(),
                        author,
                        body,
                        body_truncated,
                        created_at,
                        url,
                        author_association: String::new(),
                        edited: false,
                        minimized_reason: String::new(),
                        state,
                        review_comments,
                        review_comments_truncated,
                    });
                }
                _ => {}
            }
        }
    }

    Ok(PullRequestTimelinePage {
        number,
        items,
        total_count,
        has_next_page,
        end_cursor,
    })
}

/// Fetches one paginated page of a pull request's GraphQL conversation
/// timeline via `gh api graphql`. Read-only and lazily requested by the UI.
pub fn fetch_pull_request_timeline(
    repo_path: &str,
    number: u64,
    after: Option<&str>,
    page_size: Option<u32>,
) -> Result<PullRequestTimelinePage, CommandError> {
    let query = pr_timeline_graphql_query(number, page_size, after)?;
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let out = capture_gh_graphql(&remote, &query, Duration::from_secs(30))?;
    let stdout = out.stdout_text();
    if out.success {
        return parse_pr_timeline_response(number, &stdout);
    }
    if serde_json::from_str::<Value>(stdout.trim())
        .is_ok_and(|v| v.get("errors").is_some() || v.get("data").is_some())
    {
        return parse_pr_timeline_response(number, &stdout);
    }
    Err(bounded_error(gh_api_error_message(&out)).into())
}

/// One review thread: a conversation anchored to a line of the diff.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    /// Line in the current diff; `None` when the thread is outdated or on the whole file.
    pub line: Option<u64>,
    /// Line the thread was started on.
    pub original_line: Option<u64>,
    /// First line of a multi-line thread.
    pub start_line: Option<u64>,
    /// `"LEFT"` (the old side) or `"RIGHT"`.
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    /// Who resolved it; empty when it is open or GitHub does not say.
    pub resolved_by: String,
    /// The end of the hunk the thread was written on: the code it is about,
    /// which the current diff no longer has once the thread is outdated.
    pub diff_hunk: String,
    pub comments: Vec<PullRequestReviewComment>,
    /// True when the thread holds more comments than the per-thread fetch cap.
    pub comments_truncated: bool,
}

/// The review threads of one pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestThreadsReport {
    pub number: u64,
    pub threads: Vec<PullRequestReviewThread>,
    pub total_count: u64,
    /// True when GitHub has threads that are not in `threads`.
    pub truncated: bool,
    /// The head these threads' lines are placed on, read with them: a push
    /// can land between the detail on screen and this read.
    pub head_oid: String,
}

/// Pages of review threads read for one pull request, 50 threads each.
const MAX_PR_THREAD_PAGES: usize = 5;

/// Builds the GraphQL query for one page of a pull request's review threads.
/// `owner`, `name` and (with `has_cursor`) `after` are bound as raw variables.
fn pr_threads_graphql_query(number: u64, has_cursor: bool) -> String {
    let (after_var, after_arg) = if has_cursor {
        (", $after: String!", ", after: $after")
    } else {
        ("", "")
    };
    format!(
        r#"query($owner: String!, $name: String!{after_var}) {{
repository(owner: $owner, name: $name) {{
  pullRequest(number: {number}) {{
    headRefOid
    reviewThreads(first: 50{after_arg}) {{
      totalCount
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        id
        isResolved
        isOutdated
        path
        subjectType
        line
        originalLine
        startLine
        diffSide
        resolvedBy {{ login }}
        opening: comments(first: 1) {{ nodes {{ diffHunk }} }}
        comments(first: 50) {{
          pageInfo {{ hasNextPage }}
          nodes {{
            id
            author {{ login }}
            body
            path
            line
            originalLine
            createdAt
            url
          }}
        }}
      }}
    }}
  }}
}}
}}"#
    )
}

/// How much of the hunk above a thread is carried. The end is kept: the thread
/// hangs off its last line.
const MAX_HUNK_BYTES: usize = 4 * 1024;

/// The last [`MAX_HUNK_BYTES`] of a hunk, starting at a line.
fn hunk_tail(hunk: &str) -> String {
    if hunk.len() <= MAX_HUNK_BYTES {
        return hunk.to_string();
    }
    let mut start = hunk.len() - MAX_HUNK_BYTES;
    while !hunk.is_char_boundary(start) {
        start += 1;
    }
    let tail = &hunk[start..];
    // The cut line is dropped even when it was cut exactly at its start, which
    // costs one line of context. A single line longer than the cap is kept as is.
    tail.split_once('\n')
        .map_or(tail, |(_, whole)| whole)
        .to_string()
}

struct ReviewThreadsPage {
    head_oid: String,
    threads: Vec<PullRequestReviewThread>,
    total_count: u64,
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// Parses one `gh api graphql` response for [`pr_threads_graphql_query`].
fn parse_pr_threads_page(number: u64, stdout: &str) -> Result<ReviewThreadsPage, CommandError> {
    let pr = graphql_pull_request(number, stdout, "review threads")?;
    let connection = pr
        .get("reviewThreads")
        .filter(|section| section.is_object())
        .ok_or_else(|| "Review threads response was missing reviewThreads".to_string())?;
    let has_next_page = |connection: &Value| {
        connection
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let nodes = |connection: &Value| -> Vec<Value> {
        connection
            .get("nodes")
            .and_then(Value::as_array)
            .map(|nodes| nodes.iter().filter(|n| !n.is_null()).cloned().collect())
            .unwrap_or_default()
    };
    let flag = |node: &Value, key: &str| node.get(key).and_then(Value::as_bool).unwrap_or(false);
    let threads = nodes(connection)
        .iter()
        .map(|node| {
            let comments = node.get("comments").unwrap_or(&Value::Null);
            // GitHub gives a thread on a whole file a line of 1 that nobody chose.
            let on_file = node.get("subjectType").and_then(Value::as_str) == Some("FILE");
            let line_at = |key: &str| node.get(key).and_then(Value::as_u64).filter(|_| !on_file);
            PullRequestReviewThread {
                id: graphql_text(node, "id"),
                path: graphql_text(node, "path"),
                line: line_at("line"),
                original_line: line_at("originalLine"),
                start_line: line_at("startLine"),
                diff_side: match node.get("diffSide").and_then(Value::as_str) {
                    Some("LEFT") => "LEFT".to_string(),
                    _ => "RIGHT".to_string(),
                },
                is_resolved: flag(node, "isResolved"),
                is_outdated: flag(node, "isOutdated"),
                resolved_by: node
                    .get("resolvedBy")
                    .map(|account| graphql_text(account, "login"))
                    .unwrap_or_default(),
                diff_hunk: node
                    .pointer("/opening/nodes/0/diffHunk")
                    .and_then(Value::as_str)
                    .map(|hunk| hunk_tail(&sanitize_gh_body(hunk)))
                    .unwrap_or_default(),
                comments: nodes(comments)
                    .iter()
                    .map(parse_review_comment_node)
                    .collect(),
                comments_truncated: has_next_page(comments),
            }
        })
        .collect();
    Ok(ReviewThreadsPage {
        head_oid: graphql_text(&pr, "headRefOid"),
        threads,
        total_count: connection
            .get("totalCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        has_next_page: has_next_page(connection),
        end_cursor: connection
            .pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from),
    })
}

/// One page of a paged `gh api graphql` read; `after` is bound when there is a cursor.
fn capture_pr_graphql_page(
    remote: &GitHubRepoRef,
    query: &str,
    after: Option<&str>,
) -> Result<String, CommandError> {
    let out = match after {
        Some(after) => capture_gh_graphql_with_vars(
            remote,
            query,
            &[("after", after)],
            Duration::from_secs(30),
        )?,
        None => capture_gh_graphql(remote, query, Duration::from_secs(30))?,
    };
    let stdout = out.stdout_text();
    // gh exits non-zero on a GraphQL error but still prints the body that says why.
    if !out.success
        && !serde_json::from_str::<Value>(stdout.trim())
            .is_ok_and(|v| v.get("errors").is_some() || v.get("data").is_some())
    {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    Ok(stdout)
}

/// Fetches a pull request's review threads via `gh api graphql`, up to
/// [`MAX_PR_THREAD_PAGES`]. Read-only and lazily requested by the UI.
pub fn fetch_pull_request_threads(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestThreadsReport, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    read_thread_pages(number, |cursor| {
        let query = pr_threads_graphql_query(number, cursor.is_some());
        capture_pr_graphql_page(&remote, &query, cursor)
    })
}

/// The pages of one read, joined into its report.
fn read_thread_pages(
    number: u64,
    mut read: impl FnMut(Option<&str>) -> Result<String, CommandError>,
) -> Result<PullRequestThreadsReport, CommandError> {
    let mut report = PullRequestThreadsReport {
        number,
        threads: Vec::new(),
        total_count: 0,
        truncated: false,
        head_oid: String::new(),
    };
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PR_THREAD_PAGES {
        let page = parse_pr_threads_page(number, &read(cursor.as_deref())?)?;
        report.total_count = page.total_count;
        report.head_oid = page.head_oid;
        for thread in page.threads {
            // A thread that moved between two page reads is listed once.
            if !report.threads.iter().any(|seen| seen.id == thread.id) {
                report.threads.push(thread);
            }
        }
        report.truncated = page.has_next_page;
        if !page.has_next_page || page.end_cursor.is_none() {
            break;
        }
        cursor = page.end_cursor;
    }
    // GitHub can withhold a thread it counts, with no further page to ask for.
    report.truncated |= (report.threads.len() as u64) < report.total_count;
    Ok(report)
}

/// One changed file and the reader's own mark on it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileViewed {
    pub path: String,
    /// `"VIEWED"`, `"UNVIEWED"`, or `"DISMISSED"`: viewed, and changed since.
    pub state: String,
}

/// Which files of a pull request the signed-in reader has marked viewed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestViewedFiles {
    pub number: u64,
    /// GraphQL node ID, which [`PrAction::SetFileViewed`] needs.
    pub pull_request_id: String,
    pub files: Vec<PullRequestFileViewed>,
    /// True when GitHub has files that are not in `files`.
    pub truncated: bool,
}

/// Pages of viewed marks read for one pull request, 100 files each: GitHub
/// lists no more than 3,000 files of a pull request.
const MAX_PR_VIEWED_PAGES: usize = 30;

/// Builds the GraphQL query for one page of a pull request's viewed marks.
/// `owner`, `name` and (with `has_cursor`) `after` are bound as raw variables.
fn pr_viewed_files_graphql_query(number: u64, has_cursor: bool) -> String {
    let (after_var, after_arg) = if has_cursor {
        (", $after: String!", ", after: $after")
    } else {
        ("", "")
    };
    format!(
        r#"query($owner: String!, $name: String!{after_var}) {{
repository(owner: $owner, name: $name) {{
  pullRequest(number: {number}) {{
    id
    files(first: 100{after_arg}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{ path viewerViewedState }}
    }}
  }}
}}
}}"#
    )
}

/// Adds one `gh api graphql` response for [`pr_viewed_files_graphql_query`] to
/// `report` and returns the cursor of the next page.
fn append_pr_viewed_page(
    report: &mut PullRequestViewedFiles,
    stdout: &str,
) -> Result<Option<String>, CommandError> {
    let pr = graphql_pull_request(report.number, stdout, "viewed files")?;
    // GitHub answers `files: null` when it can't compute the diff.
    let files = pr
        .get("files")
        .filter(|files| !files.is_null())
        .ok_or_else(|| "GitHub did not list the files of this pull request".to_string())?;
    report.pull_request_id = graphql_text(&pr, "id");
    for node in files
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let path = graphql_text(node, "path");
        if path.is_empty() {
            continue;
        }
        report.files.push(PullRequestFileViewed {
            path,
            state: match node.get("viewerViewedState").and_then(Value::as_str) {
                Some(state @ ("VIEWED" | "DISMISSED")) => state.to_string(),
                _ => "UNVIEWED".to_string(),
            },
        });
    }
    report.truncated = files
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(files
        .pointer("/pageInfo/endCursor")
        .and_then(Value::as_str)
        .filter(|cursor| report.truncated && !cursor.is_empty())
        .map(String::from))
}

/// Reads the reader's viewed marks via `gh api graphql`, up to
/// [`MAX_PR_VIEWED_PAGES`]. Read-only and lazily requested by the UI.
pub fn fetch_pull_request_viewed_files(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestViewedFiles, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let mut report = PullRequestViewedFiles {
        number,
        pull_request_id: String::new(),
        files: Vec::new(),
        truncated: false,
    };
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PR_VIEWED_PAGES {
        let query = pr_viewed_files_graphql_query(number, cursor.is_some());
        let stdout = capture_pr_graphql_page(&remote, &query, cursor.as_deref())?;
        cursor = append_pr_viewed_page(&mut report, &stdout)?;
        if cursor.is_none() {
            break;
        }
    }
    Ok(report)
}

/// The pull request description as GitHub has it now, uncapped and unsanitized,
/// read right before a checklist item in it is patched.
pub fn fetch_pr_body(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<String, CommandError> {
    #[derive(Deserialize)]
    struct GhPrBody {
        body: String,
    }
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let stdout = run_gh(
        remote,
        &["pr", "view", &number.to_string(), "--json", "body"],
        Duration::from_secs(30),
        Some(&repo),
    )?;
    serde_json::from_slice::<GhPrBody>(&stdout)
        .map(|pr| pr.body)
        .map_err(|e| format!("could not parse gh pull-request description: {e}").into())
}

/// The checked state of every task checkbox the Markdown renderer draws for
/// `body`, in document order: the boxes the reader sees and clicks. Rendered
/// as the description is, with fold tags taken out: a list inside `<details>`
/// can have boxes there that it has nowhere else, and they count.
fn rendered_task_states(body: &str) -> Result<Vec<bool>, CommandError> {
    let html = crate::markdown::render_github(body)?.html;
    Ok(html
        .split("<input ")
        .skip(1)
        .filter_map(|rest| rest.split_once('>').map(|(tag, _)| tag))
        .filter(|tag| tag.contains("type=\"checkbox\""))
        .map(|tag| tag.contains("checked=\"\""))
        .collect())
}

/// Byte offsets of the character inside every `[ ]` / `[x]` / `[X]` in `body`
/// whose state is `checked`. Only some are task items: code, comments and
/// prose can hold the same three characters.
fn checkbox_state_offsets(body: &str, checked: bool) -> Vec<usize> {
    body.as_bytes()
        .windows(3)
        .enumerate()
        .filter(|(_, w)| {
            w[0] == b'['
                && w[2] == b']'
                && if checked {
                    matches!(w[1], b'x' | b'X')
                } else {
                    w[1] == b' '
                }
        })
        .map(|(at, _)| at + 1)
        .collect()
}

/// How many `[ ]` a checklist toggle will try before it gives up; each try is
/// one render of the description.
const MAX_CHECKBOX_CANDIDATES: usize = 256;

/// Refuses to overwrite a description that is no longer the one the reader was
/// shown. `expected_body` is that shown text, with hidden characters stripped.
pub fn ensure_pr_body_unchanged(
    remote_body: &str,
    expected_body: &str,
) -> Result<(), CommandError> {
    if sanitize_gh_body(remote_body) == expected_body {
        return Ok(());
    }
    Err(
        "Conflict: the pull request description changed on GitHub since you loaded it. Reload the pull request and try again."
            .into(),
    )
}

/// The description to save for an edit of `expected_body` into `edited`,
/// refusing when GitHub no longer has `expected_body`.
///
/// The reader edits a copy without the hidden characters, such as the tag
/// characters that spell out a flag emoji. Those outside the changed part are
/// put back; bidirectional overrides and control characters stay out.
pub fn merge_edited_pr_body(
    remote_body: &str,
    expected_body: &str,
    edited: &str,
) -> Result<String, CommandError> {
    ensure_pr_body_unchanged(remote_body, expected_body)?;
    let before: Vec<char> = expected_body.chars().collect();
    let after: Vec<char> = edited.chars().collect();
    let head = before
        .iter()
        .zip(&after)
        .take_while(|(old, new)| old == new)
        .count();
    let tail = before[head..]
        .iter()
        .rev()
        .zip(after[head..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let tail_start = before.len() - tail;
    let (mut start, mut end) = (String::new(), String::new());
    // Characters of `expected_body` passed so far.
    let mut shown = 0;
    for c in remote_body.chars() {
        if is_hidden_in_gh_body(c) {
            if c.is_control() || BIDI_OVERRIDE_CHARS.contains(&c) {
                continue;
            }
            if shown < head {
                start.push(c);
            } else if shown > tail_start {
                end.push(c);
            }
            continue;
        }
        if shown < head {
            start.push(c);
        } else if shown >= tail_start {
            end.push(c);
        }
        shown += 1;
    }
    start.extend(&after[head..after.len() - tail]);
    start.push_str(&end);
    Ok(start)
}

/// Toggles the `item_index`-th task checkbox of `remote_body`, refusing when
/// the description is no longer the `expected_body` the reader was looking at.
///
/// `item_index` counts the boxes the renderer drew, so the renderer also
/// decides which `[ ]` in the source that box is: the one whose toggle flips
/// that box and no other. A `[ ]` inside a code block or an HTML comment (pull
/// request templates have them) flips nothing and is never picked.
///
/// Only that one byte changes; everything else, `\r\n` line endings included,
/// is preserved verbatim.
pub fn patch_checklist_item_body(
    remote_body: &str,
    expected_body: &str,
    item_index: usize,
    expected_checked: bool,
) -> Result<String, CommandError> {
    ensure_pr_body_unchanged(remote_body, expected_body)?;
    let shown = sanitize_gh_body(remote_body);
    let mut wanted = rendered_task_states(&shown)?;
    match wanted.get_mut(item_index) {
        Some(state) if *state == expected_checked => *state = !expected_checked,
        _ => {
            return Err(
                "Conflict: this checklist item is not the one shown. Reload the pull request and try again."
                    .into(),
            )
        }
    }
    let replacement = if expected_checked { " " } else { "x" };
    for at in checkbox_state_offsets(remote_body, expected_checked)
        .into_iter()
        .take(MAX_CHECKBOX_CANDIDATES)
    {
        let mut patched = remote_body.to_string();
        patched.replace_range(at..at + 1, replacement);
        if rendered_task_states(&sanitize_gh_body(&patched))? == wanted {
            return Ok(patched);
        }
    }
    Err(
        "This checklist item could not be found in the description's source. Edit it on GitHub."
            .into(),
    )
}

/// Builds the exact `gh pr edit <number> --body <body>` argv for a checklist
/// update, judged by the command gate and executed verbatim by [`run_pr_action`].
pub fn pr_edit_body_argv(
    remote: &GitHubRepoRef,
    number: u64,
    body: &str,
) -> Result<Vec<String>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    validate_gh_body("Pull request", body)?;
    let mut args = vec![
        "gh".to_string(),
        "pr".to_string(),
        "edit".to_string(),
        number.to_string(),
        "--body".to_string(),
        body.to_string(),
    ];
    args.extend(gh_repo_flags(remote));
    Ok(args)
}

/// A GraphQL node ID: an opaque base64-like token, never flag-shaped.
fn validate_gh_node_id(subject: &str, id: &str) -> Result<(), String> {
    let valid = !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '=' | '+' | '/'));
    if valid {
        Ok(())
    } else {
        Err(format!("{subject} ID is not a GitHub node ID"))
    }
}

/// Validates a GitHub login (or `org/team` when `allow_team` is true) before
/// passing it to `gh` argv, preventing flag injection and control characters.
fn validate_gh_handle(subject: &str, raw: &str, allow_team: bool) -> Result<(), String> {
    let value = raw.trim();
    if value.is_empty() || value.len() > 100 {
        return Err(format!("{subject} handle must be 1 to 100 characters"));
    }
    if value.starts_with('-')
        || value.ends_with('-')
        || value.starts_with('/')
        || value.ends_with('/')
    {
        return Err(format!("{subject} handle \"{value}\" is invalid"));
    }
    if value
        .chars()
        .any(|c| is_unsafe_gh_control_or_bidi(c, false))
    {
        return Err(format!("{subject} handle contains unsupported characters"));
    }
    let slash_count = value.chars().filter(|&c| c == '/').count();
    if slash_count > usize::from(allow_team) {
        return Err(format!("{subject} handle \"{value}\" is invalid"));
    }
    let valid_chars = value.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/') || (c == '@' && value == "@me")
    });
    if !valid_chars {
        return Err(format!(
            "{subject} handle \"{value}\" contains unsupported characters"
        ));
    }
    Ok(())
}

/// Validates a GitHub label name before passing it to `gh --label`, preventing
/// flag injection (leading `-`) and control/bidi characters.
fn validate_gh_label(raw: &str) -> Result<(), String> {
    let value = raw.trim();
    if value.is_empty() || value.len() > 100 {
        return Err("Label name must be 1 to 100 characters".into());
    }
    if value.starts_with('-') {
        return Err(format!("Label name \"{value}\" must not start with '-'"));
    }
    if value
        .chars()
        .any(|c| is_unsafe_gh_control_or_bidi(c, false))
    {
        return Err("Label name contains unsupported characters".into());
    }
    Ok(())
}

/// A repository pull request template discovered from `.github/` or `docs/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTemplateInfo {
    /// Human-readable label (e.g. `default` or the template file stem).
    pub name: String,
    /// Repository-relative path in slash form.
    pub path: String,
    /// Template Markdown contents (bounded).
    pub content: String,
}

const MAX_PR_TEMPLATE_BYTES: usize = 64 * 1024;
const MAX_PR_TEMPLATES: usize = 32;
/// Entries of a template folder that are looked at.
const MAX_PR_TEMPLATE_ENTRIES: usize = 1_000;

/// Discovers pull request templates in `repo_path` in GitHub's standard
/// locations: `.github/pull_request_template.md`, `.github/PULL_REQUEST_TEMPLATE.md`,
/// `docs/pull_request_template.md`, and `.github/PULL_REQUEST_TEMPLATE/*.md`.
pub fn list_pr_templates(repo_path: &str) -> Result<Vec<PrTemplateInfo>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let root = repo
        .canonicalize()
        .map_err(|e| format!("Cannot resolve repository path '{}': {e}", repo.display()))?;
    let mut templates = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    let single_candidates = [
        ".github/pull_request_template.md",
        ".github/PULL_REQUEST_TEMPLATE.md",
        "docs/pull_request_template.md",
        "docs/PULL_REQUEST_TEMPLATE.md",
    ];
    for rel in single_candidates {
        if let Some(content) = read_pr_template(&root, rel, &mut seen_paths) {
            templates.push(PrTemplateInfo {
                name: "Default template".into(),
                path: rel.into(),
                content,
            });
        }
    }

    for dir_rel in [
        ".github/PULL_REQUEST_TEMPLATE",
        ".github/pull_request_template",
    ] {
        let Ok(entries) = std::fs::read_dir(root.join(dir_rel)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .take(MAX_PR_TEMPLATE_ENTRIES)
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            })
            .collect();
        names.sort();
        for name in names {
            if templates.len() >= MAX_PR_TEMPLATES {
                break;
            }
            let path = format!("{dir_rel}/{name}");
            let Some(content) = read_pr_template(&root, &path, &mut seen_paths) else {
                continue;
            };
            let stem = Path::new(&name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(&name)
                .replace(['_', '-'], " ");
            templates.push(PrTemplateInfo {
                name: stem,
                path,
                content,
            });
        }
    }

    Ok(templates)
}

/// The first [`MAX_PR_TEMPLATE_BYTES`] of one template below `root`, or `None`
/// when there is no such file or it was read under another spelling already.
///
/// What is read here goes into a description that is published, and the files
/// are whatever the repository's author committed. So a symlink at any step of
/// the path is refused, also one that stays in the checkout, where it could
/// lead to an untracked `.env`. GitHub does not follow them either.
fn read_pr_template(
    root: &Path,
    rel: &str,
    seen: &mut std::collections::HashSet<std::path::PathBuf>,
) -> Option<String> {
    use std::io::Read;
    let full = root.join(rel);
    let file = match crate::fs_entry::open_nofollow_pinned(&full) {
        Ok(file) => file,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("pull request template {rel} was not read: {error}");
            }
            return None;
        }
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    if !seen.insert(full.canonicalize().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PR_TEMPLATE_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Title and Markdown description drafted from local commits or an AI route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDraftSuggestion {
    pub title: String,
    pub body: String,
    /// How many commits the text is from.
    pub commit_count: usize,
    /// There are more commits: these are the newest ones.
    #[serde(default)]
    pub truncated: bool,
    /// `"commits"` when built deterministically, or the AI provider name.
    pub provider: String,
    /// True when AI generation was requested but fell back to commit-log fill.
    pub fallback: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// The most commits a pull request draft is written from.
const MAX_PR_DRAFT_COMMITS: usize = 50;

/// Builds a deterministic pull request title and Markdown summary from local
/// `base..head` commits without making any network calls.
pub fn fill_pr_draft_from_commits(
    repo_path: &str,
    base: &str,
    head: &str,
) -> Result<PrDraftSuggestion, CommandError> {
    pr_draft_and_base(repo_path, base, head).map(|(draft, _)| draft)
}

/// [`fill_pr_draft_from_commits`], and the commit it took `base` to be: the one
/// the preflight compares with, so a local base that is behind adds nothing.
pub(crate) fn pr_draft_and_base(
    repo_path: &str,
    base: &str,
    head: &str,
) -> Result<(PrDraftSuggestion, String), CommandError> {
    let repo = validate_repo(repo_path)?;
    let base = base.trim();
    let head = head.trim();
    crate::engine::git_writer::validate_ref_name(base)
        .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
    crate::engine::git_writer::validate_ref_name(head)
        .map_err(|e| e.wrap(|e| format!("Head branch: {e}")))?;
    if base == head {
        return Err(format!("The head and base branch are both {head}").into());
    }

    let base_oid = pr_preflight::base_commit(&repo, base).ok_or_else(|| {
        format!("The base branch {base} is not in this checkout. Fetch it first.")
    })?;
    let range = format!("{base_oid}..{head}");
    let limit = format!("--max-count={}", MAX_PR_DRAFT_COMMITS + 1);
    let raw = git_text(
        &repo,
        &[
            "log",
            "--no-merges",
            &limit,
            "--format=%s%x1f%b%x1e",
            &range,
        ],
    )?;

    let mut commits: Vec<(String, String)> = raw
        .split('\x1e')
        .filter_map(|rec| {
            let trimmed = rec.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (subject, body) = trimmed.split_once('\x1f').unwrap_or((trimmed, ""));
            let subject = subject.trim().to_string();
            if subject.is_empty() {
                return None;
            }
            Some((subject, body.trim().to_string()))
        })
        .collect();

    if commits.is_empty() {
        return Err(format!("No commits found in {base}..{head}").into());
    }

    let truncated = commits.len() > MAX_PR_DRAFT_COMMITS;
    commits.truncate(MAX_PR_DRAFT_COMMITS);
    let commit_count = commits.len();
    let (title, body) = if commit_count == 1 {
        let (ref subject, ref commit_body) = commits[0];
        let body = if commit_body.is_empty() {
            format!("## Summary\n\n- {subject}\n")
        } else {
            commit_body.clone()
        };
        (subject.clone(), body)
    } else {
        let title = humanize_branch_title(head).unwrap_or_else(|| commits[0].0.clone());
        let mut lines = vec!["## Summary".to_string(), String::new()];
        for (subject, commit_body) in &commits {
            lines.push(format!("- {subject}"));
            if !commit_body.is_empty() {
                for body_line in commit_body.lines().take(4) {
                    let b = body_line.trim();
                    if !b.is_empty() {
                        lines.push(format!("  {b}"));
                    }
                }
            }
        }
        lines.push(String::new());
        (title, lines.join("\n"))
    };

    let draft = PrDraftSuggestion {
        title,
        body,
        commit_count,
        truncated,
        provider: "commits".into(),
        fallback: false,
        warnings: Vec::new(),
    };
    Ok((draft, base_oid))
}

fn humanize_branch_title(branch: &str) -> Option<String> {
    let tail = branch.rsplit('/').next().unwrap_or(branch).trim();
    let cleaned = tail.replace(['-', '_'], " ");
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let joined = words.join(" ");
    let mut chars = joined.chars();
    let first = chars.next()?;
    Some(format!("{}{}", first.to_uppercase(), chars.as_str()))
}

/// Scope for cross-repository pull request search (`gh search prs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossRepoInboxScope {
    Authored,
    ReviewRequested,
    Involves,
}

impl CrossRepoInboxScope {
    fn gh_qualifier(self) -> &'static str {
        match self {
            Self::Authored => "author:@me",
            Self::ReviewRequested => "review-requested:@me",
            Self::Involves => "involves:@me",
        }
    }
}

/// One pull request row returned by `gh search prs --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrossRepoPrItem {
    pub repo_slug: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
    pub author: String,
    pub updated_at: String,
    pub url: String,
}

/// Result of [`load_cross_repo_pr_inbox`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrossRepoPrInbox {
    pub scope: CrossRepoInboxScope,
    pub items: Vec<CrossRepoPrItem>,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
struct GhSearchPrRow {
    number: u64,
    title: String,
    #[serde(default)]
    state: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(default)]
    author: Option<GhAuthor>,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    url: String,
    repository: GhSearchRepository,
}

#[derive(Debug, Deserialize)]
struct GhSearchRepository {
    #[serde(rename = "nameWithOwner")]
    name_with_owner: String,
}

const CROSS_REPO_INBOX_DEFAULT_LIMIT: usize = 30;
const CROSS_REPO_INBOX_MAX_LIMIT: usize = 50;
const GH_SEARCH_PRS_JSON_FIELDS: &str =
    "repository,number,title,state,isDraft,author,updatedAt,url";

/// Parses JSON output from `gh search prs --json repository,number,title,state,isDraft,author,updatedAt,url`
/// into [`CrossRepoPrItem`] rows, rejecting malformed payloads.
pub fn parse_pr_search_results(stdout: &[u8]) -> Result<Vec<CrossRepoPrItem>, String> {
    let rows: Vec<GhSearchPrRow> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh search prs output: {e}"))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let slug = row.repository.name_with_owner.trim().to_string();
        if slug.is_empty() || row.number == 0 || row.url.trim().is_empty() {
            return Err("gh search prs row missing required repository, number, or url".into());
        }
        items.push(CrossRepoPrItem {
            repo_slug: slug,
            number: row.number,
            title: sanitize_gh_title(&row.title),
            state: row.state,
            is_draft: row.is_draft,
            author: pr_author_login(row.author),
            updated_at: row.updated_at,
            url: row.url,
        });
    }
    Ok(items)
}

/// Fetches cross-repository open pull requests for the signed-in user using
/// `gh search prs`. Read-only and loaded lazily when the inbox tab is opened.
pub fn load_cross_repo_pr_inbox(
    scope: CrossRepoInboxScope,
    limit: Option<usize>,
) -> Result<CrossRepoPrInbox, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let clamped = limit
        .unwrap_or(CROSS_REPO_INBOX_DEFAULT_LIMIT)
        .clamp(1, CROSS_REPO_INBOX_MAX_LIMIT);
    let fetch_limit = (clamped + 1).to_string();
    let argv = vec![
        "search".to_string(),
        "prs".to_string(),
        scope.gh_qualifier().to_string(),
        "--state=open".to_string(),
        "--archived=false".to_string(),
        "--sort=updated".to_string(),
        "--limit".to_string(),
        fetch_limit,
        "--json".to_string(),
        GH_SEARCH_PRS_JSON_FIELDS.to_string(),
    ];
    let out = capture_gh_args(&argv, Duration::from_secs(30))?;
    if !out.success {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    }
    let mut items = parse_pr_search_results(&out.stdout).map_err(CommandError::from)?;
    let truncated = items.len() > clamped;
    items.truncate(clamped);
    Ok(CrossRepoPrInbox {
        scope,
        items,
        truncated,
    })
}

/// Argv of one review-thread mutation. Variables go in as `-f` (raw strings),
/// never `-F`, which would read a reply starting with `@` as a file name.
fn thread_mutation_argv(
    remote: &GitHubRepoRef,
    mutation: &str,
    thread_id: &str,
    body: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={mutation}"),
        "-f".to_string(),
        format!("threadId={thread_id}"),
    ];
    if let Some(body) = body {
        args.extend(["-f".to_string(), format!("body={body}")]);
    }
    args.extend(api_host_flags(remote));
    args
}

/// A changed file's path, as GitHub listed it.
fn validate_viewed_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return Err("The file to mark is not a path GitHub can be asked about".into());
    }
    Ok(())
}

fn pr_number_arg(number: u64) -> Result<String, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(number.to_string())
}

/// The exact argv a [`PrAction`] runs, program name included, and what
/// [`run_pr_action`] executes. The command gate judges
/// [`pr_action_judged_argv`], which is this line for all but a review sent
/// through the reviews API.
/// `head_branch` is the current branch, needed only by `Create`.
pub fn pr_action_argv(
    remote: &GitHubRepoRef,
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    let mut args: Vec<String> = vec!["gh".into(), "pr".into()];
    match action {
        PrAction::Create {
            title,
            body,
            base,
            draft,
            override_preflight: _,
            override_reason: _,
            head: action_head,
            head_remote: _,
            reviewers,
            labels,
            assignees,
        } => {
            validate_gh_title("Pull request", title)?;
            validate_gh_body("Pull request", body)?;
            crate::engine::git_writer::validate_ref_name(base)
                .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
            let head = action_head
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .or(head_branch)
                .ok_or("A pull request is opened from a branch; HEAD is detached")?;
            // `owner:branch` names a branch of a fork; no ref name holds a `:`.
            let branch = match head.split_once(':') {
                Some((owner, branch)) if is_valid_repo_component(owner) => branch,
                _ => head,
            };
            crate::engine::git_writer::validate_ref_name(branch)
                .map_err(|e| e.wrap(|e| format!("Head branch: {e}")))?;
            if head == base {
                return Err(format!("The head and base branch are both {head}").into());
            }
            for reviewer in reviewers {
                validate_gh_handle("Reviewer", reviewer, true)?;
            }
            for label in labels {
                validate_gh_label(label)?;
            }
            for assignee in assignees {
                validate_gh_handle("Assignee", assignee, false)?;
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
            for reviewer in reviewers {
                args.push("--reviewer".into());
                args.push(reviewer.trim().to_string());
            }
            for label in labels {
                args.push("--label".into());
                args.push(label.trim().to_string());
            }
            for assignee in assignees {
                args.push("--assignee".into());
                args.push(assignee.trim().to_string());
            }
        }
        PrAction::Review {
            number,
            verdict,
            body,
            commit_id,
            comments,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            validate_gh_body("Review", body)?;
            let approves = matches!(verdict, PrReviewVerdict::Approve);
            if approves {
                approval_commit(commit_id.as_deref())?;
            }
            // An approval names its commit, and `gh pr review` cannot.
            if approves || !comments.is_empty() {
                validate_batched_review(commit_id.as_deref(), comments)?;
                let endpoint = format!(
                    "repos/{}/{}/pulls/{number}/reviews",
                    remote.owner, remote.name
                );
                let mut api_args = vec![
                    "gh".to_string(),
                    "api".to_string(),
                    "--method".to_string(),
                    "POST".to_string(),
                    "-H".to_string(),
                    "Accept: application/vnd.github+json".to_string(),
                    "-H".to_string(),
                    "X-GitHub-Api-Version: 2022-11-28".to_string(),
                    endpoint,
                    "--input".to_string(),
                    "-".to_string(),
                ];
                api_args.extend(api_host_flags(remote));
                return Ok(api_args);
            }
            // An approval returned above, so these are the two that are left.
            let flag = if matches!(verdict, PrReviewVerdict::RequestChanges) {
                "--request-changes"
            } else {
                "--comment"
            };
            // gh requires a body for these two and would otherwise prompt.
            if body.trim().is_empty() {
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
            override_preflight: _,
            override_reason: _,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            if !matches!(head_oid.len(), 40 | 64)
                || !head_oid.chars().all(|c| c.is_ascii_hexdigit())
            {
                return Err("Merge needs the head commit the pull request was reviewed at".into());
            }
            let flag = method.gh_flag();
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
        PrAction::Comment { number, body } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            validate_gh_body("Comment", body)?;
            if body.trim().is_empty() {
                return Err("A comment needs a body".into());
            }
            args.extend([
                "comment".to_string(),
                number.to_string(),
                "--body".to_string(),
                body.clone(),
            ]);
        }
        PrAction::ToggleChecklistItem { .. } => {
            return Err(
                "Checklist toggle requires a freshly fetched pull request body snapshot".into(),
            );
        }
        PrAction::ReplyThread {
            number,
            thread_id,
            body,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            validate_gh_node_id("Review thread", thread_id)?;
            validate_gh_body("Reply", body)?;
            if body.trim().is_empty() {
                return Err("A reply needs a body".into());
            }
            return Ok(thread_mutation_argv(
                remote,
                REPLY_THREAD_MUTATION,
                thread_id,
                Some(body),
            ));
        }
        PrAction::ResolveThread {
            number,
            thread_id,
            resolved,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            validate_gh_node_id("Review thread", thread_id)?;
            let mutation = if *resolved {
                RESOLVE_THREAD_MUTATION
            } else {
                UNRESOLVE_THREAD_MUTATION
            };
            return Ok(thread_mutation_argv(remote, mutation, thread_id, None));
        }
        PrAction::Ready { number, undo } => {
            args.extend(["ready".to_string(), pr_number_arg(*number)?]);
            if *undo {
                args.push("--undo".into());
            }
        }
        PrAction::Edit {
            number,
            title,
            body,
            expected_body,
            base,
        } => {
            args.extend(["edit".to_string(), pr_number_arg(*number)?]);
            if title.is_none() && body.is_none() && base.is_none() {
                return Err("The edit changes nothing".into());
            }
            if let Some(title) = title {
                validate_gh_title("Pull request", title)?;
                args.extend(["--title".to_string(), title.trim().to_string()]);
            }
            if let Some(body) = body {
                if expected_body.is_none() {
                    return Err("A new description needs the one it was edited from".into());
                }
                validate_gh_body("Pull request", body)?;
                args.extend(["--body".to_string(), body.clone()]);
            }
            if let Some(base) = base {
                crate::engine::git_writer::validate_ref_name(base)
                    .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
                args.extend(["--base".to_string(), base.clone()]);
            }
        }
        PrAction::Close { number } => {
            args.extend(["close".to_string(), pr_number_arg(*number)?]);
        }
        PrAction::Reopen { number } => {
            args.extend(["reopen".to_string(), pr_number_arg(*number)?]);
        }
        PrAction::UpdateBranch { number, rebase } => {
            args.extend(["update-branch".to_string(), pr_number_arg(*number)?]);
            if *rebase {
                args.push("--rebase".into());
            }
        }
        PrAction::EnableAutoMerge {
            number,
            method,
            head_oid,
            override_preflight: _,
            override_reason: _,
        } => {
            let number = pr_number_arg(*number)?;
            if !matches!(head_oid.len(), 40 | 64)
                || !head_oid.chars().all(|c| c.is_ascii_hexdigit())
            {
                return Err(
                    "Auto-merge needs the head commit the pull request was reviewed at".into(),
                );
            }
            args.extend(
                [
                    "merge",
                    number.as_str(),
                    "--auto",
                    method.gh_flag(),
                    "--match-head-commit",
                    head_oid,
                ]
                .map(str::to_string),
            );
        }
        PrAction::DisableAutoMerge { number } => {
            args.extend([
                "merge".to_string(),
                pr_number_arg(*number)?,
                "--disable-auto".to_string(),
            ]);
        }
        PrAction::SetFileViewed {
            number,
            pull_request_id,
            path,
            viewed,
        } => {
            pr_number_arg(*number)?;
            validate_gh_node_id("Pull request", pull_request_id)?;
            validate_viewed_path(path)?;
            let mutation = if *viewed {
                MARK_FILE_VIEWED_MUTATION
            } else {
                UNMARK_FILE_VIEWED_MUTATION
            };
            let mut args: Vec<String> = [
                "gh",
                "api",
                "graphql",
                "-f",
                &format!("query={mutation}"),
                "-f",
                &format!("pullRequestId={pull_request_id}"),
                "-f",
                &format!("path={path}"),
            ]
            .map(String::from)
            .to_vec();
            args.extend(api_host_flags(remote));
            return Ok(args);
        }
    }
    args.extend(gh_repo_flags(remote));
    Ok(args)
}

fn validate_batched_review(
    commit_id: Option<&str>,
    comments: &[PrReviewComment],
) -> Result<(), CommandError> {
    if let Some(oid) = commit_id {
        if !matches!(oid.len(), 40 | 64) || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Review commit_id must be a valid commit SHA".into());
        }
    }
    for comment in comments {
        let path = comment.path.trim();
        if path.is_empty() || path.starts_with('/') {
            return Err("Inline review comment path must be a relative file path".into());
        }
        if path
            .chars()
            .any(|c| c.is_control() || BIDI_OVERRIDE_CHARS.contains(&c))
        {
            return Err("Inline review comment path must not contain control characters".into());
        }
        if comment.line == 0 {
            return Err("Inline review comment line must be at least 1".into());
        }
        if let Some(start_line) = comment.start_line {
            if start_line == 0 || start_line >= comment.line {
                return Err(
                    "Inline review comment start_line must be at least 1 and less than line".into(),
                );
            }
        }
        if comment.body.trim().is_empty() {
            return Err("Inline review comment body must not be empty".into());
        }
        validate_gh_body("Inline review comment", &comment.body)?;
    }
    Ok(())
}

/// The line the command gate judges for `action`, which runs as `run`.
///
/// A review sent through the reviews API carries its verdict on stdin, where no
/// rule reads it. The gate is shown the `gh pr review` line that means the same,
/// so a rule about approving, requesting changes or commenting holds however the
/// review is sent. `gh pr review` has no flag for a commit, so none is added.
/// Every other action is judged as it runs.
pub fn pr_action_judged_argv(
    remote: &GitHubRepoRef,
    action: &PrAction,
    run: &[String],
) -> Vec<String> {
    let PrAction::Review {
        number,
        verdict,
        body,
        ..
    } = action
    else {
        return run.to_vec();
    };
    let flag = match verdict {
        PrReviewVerdict::Approve => "--approve",
        PrReviewVerdict::RequestChanges => "--request-changes",
        PrReviewVerdict::Comment => "--comment",
    };
    let mut argv: Vec<String> = ["gh", "pr", "review", &number.to_string(), flag]
        .map(String::from)
        .to_vec();
    if !body.trim().is_empty() {
        argv.extend(["--body".to_string(), body.clone()]);
    }
    argv.extend(gh_repo_flags(remote));
    argv
}

/// Every line the command gate judges for `action`, which runs as `run`: what
/// it means ([`pr_action_judged_argv`]) where that differs from the line that
/// runs, and then the line that runs.
pub fn pr_action_gate_lines(
    remote: &GitHubRepoRef,
    action: &PrAction,
    run: &[String],
) -> Vec<Vec<String>> {
    let meant = pr_action_judged_argv(remote, action, run);
    if meant == run {
        vec![meant]
    } else {
        vec![meant, run.to_vec()]
    }
}

/// Puts each of [`pr_action_gate_lines`] to `judge`; one refusal refuses. The
/// verdict returned is the first that is not a clean allow.
pub fn judge_pr_action<E: From<String>>(
    lines: &[Vec<String>],
    mut judge: impl FnMut(&[&str]) -> Result<PolicyVerdict, E>,
) -> Result<PolicyVerdict, E> {
    let mut answer: Option<PolicyVerdict> = None;
    for line in lines {
        let words: Vec<&str> = line.iter().map(String::as_str).collect();
        let verdict = judge(&words)?;
        if answer
            .as_ref()
            .is_none_or(|kept| kept.status == PolicyStatus::Allowed)
        {
            answer = Some(verdict);
        }
    }
    answer.ok_or_else(|| {
        E::from("There was no command line to judge, so nothing was run.".to_string())
    })
}

/// The review GitHub says it created, checked against what was sent. A POST to
/// a renamed or moved repository can be redirected and replayed as a GET, which
/// answers with success and creates nothing, so success alone is not believed.
fn posted_review_url(sent: &[u8], answer: &[u8]) -> Result<String, CommandError> {
    let sent: Value = serde_json::from_slice(sent).unwrap_or_default();
    let answer: Value = serde_json::from_slice(answer).unwrap_or_default();
    let field = |from: &Value, key: &str| {
        from.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let approval = field(&sent, "event") == "APPROVE";
    let state = field(&answer, "state");
    let commit = field(&sent, "commit_id");
    let same_commit =
        commit.is_empty() || field(&answer, "commit_id").eq_ignore_ascii_case(&commit);
    // An approval must be one; any other review must at least be a review.
    let is_review = if approval {
        state == "APPROVED"
    } else {
        !state.is_empty()
    };
    if is_review && same_commit {
        return Ok(field(&answer, "html_url"));
    }
    let (missing, again) = if approval {
        let short: String = commit.chars().take(7).collect();
        (format!("an approval of commit {short}"), "approving again")
    } else {
        (
            "the review".to_string(),
            "sending it again, or its comments may be posted twice",
        )
    };
    Err(format!("GitHub's answer doesn't show {missing}, so Waylode can't confirm it was recorded. Check the pull request on GitHub before {again}. If the repository was renamed or moved, point the remote at its new address.").into())
}

/// The commit an approval names: the full id of the head that was on screen.
fn approval_commit(commit_id: Option<&str>) -> Result<&str, CommandError> {
    commit_id
        .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            "Waylode needs the full id of the commit that was reviewed, and has none, so nothing was approved. Read the pull request again and retry.".into()
        })
}

/// Refuses an approval once the pull request's head is no longer the commit it
/// names. GitHub's reviews API accepts an older `commit_id`, so the comparison
/// is made here, just before the review is sent. Any other action passes.
pub fn ensure_approval_head(
    repo_path: &str,
    remote: &GitHubRepoRef,
    action: &PrAction,
) -> Result<(), CommandError> {
    let PrAction::Review {
        number,
        verdict: PrReviewVerdict::Approve,
        commit_id,
        ..
    } = action
    else {
        return Ok(());
    };
    let shown = approval_commit(commit_id.as_deref())?;
    let head = read_head_of(&validate_repo(repo_path)?, remote, *number).map_err(|e| {
        e.wrap(|e| {
            format!("Couldn't read the pull request's current head commit, so nothing was approved: {e}")
        })
    })?;
    if head.is_empty() {
        return Err("Couldn't read the pull request's current head commit, so nothing was approved. Try again.".into());
    }
    if !head.eq_ignore_ascii_case(shown) {
        let short = |oid: &str| oid.chars().take(7).collect::<String>();
        return Err(format!(
            "The pull request's head is now {}, not {}, the commit that was reviewed, so nothing was approved. Read the new commits and approve again.",
            short(&head),
            short(shown)
        )
        .into());
    }
    Ok(())
}

/// Serializes the JSON request body piped to `gh api --input -` when a
/// [`PrAction`] approves or submits inline review comments, or returns
/// `Ok(None)` when the action uses `gh pr` CLI flags alone.
pub fn pr_action_stdin(action: &PrAction) -> Result<Option<Vec<u8>>, CommandError> {
    let PrAction::Review {
        verdict,
        body,
        commit_id,
        comments,
        ..
    } = action
    else {
        return Ok(None);
    };
    if matches!(verdict, PrReviewVerdict::Approve) {
        approval_commit(commit_id.as_deref())?;
    } else if comments.is_empty() {
        return Ok(None);
    }
    validate_gh_body("Review", body)?;
    validate_batched_review(commit_id.as_deref(), comments)?;
    let event = match verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    };
    let serialized_comments: Vec<Value> = comments
        .iter()
        .map(|comment| {
            let mut obj = serde_json::Map::new();
            obj.insert("path".into(), Value::String(comment.path.clone()));
            obj.insert("line".into(), Value::Number(comment.line.into()));
            obj.insert(
                "side".into(),
                Value::String(comment.side.as_github_str().into()),
            );
            obj.insert("body".into(), Value::String(comment.body.clone()));
            if let Some(start_line) = comment.start_line {
                obj.insert("start_line".into(), Value::Number(start_line.into()));
                let start_side = comment.start_side.unwrap_or(comment.side);
                obj.insert(
                    "start_side".into(),
                    Value::String(start_side.as_github_str().into()),
                );
            }
            Value::Object(obj)
        })
        .collect();
    let mut payload = serde_json::Map::new();
    payload.insert("event".into(), Value::String(event.into()));
    if !body.is_empty() || !comments.is_empty() {
        payload.insert("body".into(), Value::String(body.clone()));
    }
    if let Some(oid) = commit_id.as_deref().filter(|s| !s.is_empty()) {
        payload.insert("commit_id".into(), Value::String(oid.to_string()));
    }
    if !serialized_comments.is_empty() {
        payload.insert("comments".into(), Value::Array(serialized_comments));
    }
    let bytes = serde_json::to_vec(&Value::Object(payload))
        .map_err(|e| format!("could not serialize pull request review payload: {e}"))?;
    Ok(Some(bytes))
}

fn is_valid_github_slug_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_pr_reviews_endpoint(endpoint: &str) -> bool {
    if endpoint.contains('?') || endpoint.contains('#') || endpoint.contains('\\') {
        return false;
    }
    let parts: Vec<&str> = endpoint.split('/').collect();
    if parts.len() != 6 {
        return false;
    }
    parts[0] == "repos"
        && is_valid_github_slug_segment(parts[1])
        && is_valid_github_slug_segment(parts[2])
        && parts[3] == "pulls"
        && !parts[4].is_empty()
        && parts[4].chars().all(|c| c.is_ascii_digit())
        && parts[4].parse::<u64>().ok().is_some_and(|n| n > 0)
        && parts[5] == "reviews"
}

/// `words` without the trailing `--hostname <host>` of [`api_host_flags`].
fn without_hostname<'a, 'b>(words: &'a [&'b str]) -> &'a [&'b str] {
    match words {
        [command @ .., "--hostname", host] if !host.trim().is_empty() && !host.starts_with('-') => {
            command
        }
        command => command,
    }
}

/// Whether `argv` sets one viewed mark exactly as [`pr_action_argv`] builds it.
fn is_file_viewed_argv(argv: &[String]) -> bool {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let ["gh", "api", "graphql", "-f", query, "-f", id, "-f", path] = without_hostname(&words)
    else {
        return false;
    };
    matches!(
        query.strip_prefix("query="),
        Some(MARK_FILE_VIEWED_MUTATION | UNMARK_FILE_VIEWED_MUTATION)
    ) && id
        .strip_prefix("pullRequestId=")
        .is_some_and(|id| validate_gh_node_id("Pull request", id).is_ok())
        && path
            .strip_prefix("path=")
            .is_some_and(|path| validate_viewed_path(path).is_ok())
}

/// Whether `argv` is one of the three review-thread mutations exactly as
/// [`thread_mutation_argv`] builds them. Any other GraphQL document is not.
fn is_thread_mutation_argv(argv: &[String]) -> bool {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let words = without_hostname(&words);
    let (query, thread, has_body) = match words {
        ["gh", "api", "graphql", "-f", query, "-f", thread] => (*query, *thread, false),
        ["gh", "api", "graphql", "-f", query, "-f", thread, "-f", body]
            if body.starts_with("body=") =>
        {
            (*query, *thread, true)
        }
        _ => return false,
    };
    let known = match query.strip_prefix("query=") {
        Some(REPLY_THREAD_MUTATION) => has_body,
        Some(RESOLVE_THREAD_MUTATION | UNRESOLVE_THREAD_MUTATION) => !has_body,
        _ => false,
    };
    known
        && thread
            .strip_prefix("threadId=")
            .is_some_and(|id| validate_gh_node_id("Review thread", id).is_ok())
}

/// Accepts what [`pr_action_argv`] builds and nothing else through `gh api`.
/// `Ok(true)` is the reviews POST, which reads its payload from stdin.
fn validate_pr_action_argv(argv: &[String], has_stdin: bool) -> Result<bool, CommandError> {
    if argv.first().map(String::as_str) != Some("gh") {
        return Err("Not a pull-request command".into());
    }
    match argv.get(1).map(String::as_str) {
        Some("pr") => Ok(false),
        Some("api")
            if !has_stdin && (is_thread_mutation_argv(argv) || is_file_viewed_argv(argv)) =>
        {
            Ok(false)
        }
        Some("api") => {
            let mut saw_method_post = false;
            let mut saw_input_stdin = false;
            let mut endpoint: Option<&str> = None;
            let mut idx = 2;
            while idx < argv.len() {
                match argv[idx].as_str() {
                    "--method" => {
                        if saw_method_post || argv.get(idx + 1).map(String::as_str) != Some("POST")
                        {
                            return Err("Unsupported gh api pull-request review method".into());
                        }
                        saw_method_post = true;
                        idx += 2;
                    }
                    "--input" => {
                        if saw_input_stdin || argv.get(idx + 1).map(String::as_str) != Some("-") {
                            return Err("Unsupported gh api pull-request review input".into());
                        }
                        saw_input_stdin = true;
                        idx += 2;
                    }
                    "-H" => {
                        let Some(header) = argv.get(idx + 1) else {
                            return Err("Missing gh api header value".into());
                        };
                        if header.trim().is_empty() {
                            return Err("Empty gh api header value".into());
                        }
                        idx += 2;
                    }
                    "--hostname" => {
                        let Some(host) = argv.get(idx + 1) else {
                            return Err("Missing gh api hostname value".into());
                        };
                        if host.trim().is_empty() || host.starts_with('-') {
                            return Err("Invalid gh api hostname value".into());
                        }
                        idx += 2;
                    }
                    token if token.starts_with('-') => {
                        return Err(format!(
                            "Unsupported gh api flag in pull-request action: {token}"
                        )
                        .into());
                    }
                    token => {
                        if endpoint.is_some() || !is_pr_reviews_endpoint(token) {
                            return Err("Not a pull-request review API endpoint".into());
                        }
                        endpoint = Some(token);
                        idx += 1;
                    }
                }
            }
            if !saw_method_post || !saw_input_stdin || endpoint.is_none() || !has_stdin {
                return Err("Incomplete gh api pull-request review command".into());
            }
            Ok(true)
        }
        _ => Err("Not a pull-request command".into()),
    }
}

/// Runs an argv [`pr_action_argv`] built, never a rebuild of it. Accepts `gh pr ...`, a scoped `gh api` pull-request
/// reviews POST with JSON stdin bytes, or a review-thread or viewed-mark
/// GraphQL mutation.
pub fn run_pr_action(
    repo_path: &str,
    argv: &[String],
    stdin: Option<&[u8]>,
) -> Result<String, CommandError> {
    let is_api_review =
        validate_pr_action_argv(argv, stdin.is_some_and(|bytes| !bytes.is_empty()))?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    if is_api_review {
        let stdin_bytes = stdin.ok_or("Missing JSON payload for pull-request review")?;
        let out = capture_command_with_stdin(
            "gh",
            &refs,
            Some(&repo),
            Duration::from_secs(120),
            &[],
            stdin_bytes,
        )?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(bounded_error(detail).into());
        }
        return posted_review_url(stdin_bytes, &out.stdout);
    }
    let stdout = run_command_in("gh", &refs, Duration::from_secs(120), Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    if argv.get(1).map(String::as_str) == Some("api") {
        // These mutations print the response document, which is not a message
        // to show. gh exits non-zero when it carries GraphQL errors.
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

pub fn load_github_context(repo_path: &str) -> GitHubContext {
    let gh = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&gh);
    let NamedGitHubRemote {
        name: remote_name,
        github: remote,
    } = match discover_named_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => {
            if let Ok(Some(named_forge)) = forge::discover_named_forge_remote(repo_path) {
                if named_forge.repo.kind != forge::ForgeKind::GitHub {
                    let mut ctx = forge::load_non_github_forge_context(&named_forge.repo);
                    ctx.remote_name = named_forge.remote_name;
                    return ctx;
                }
            }
            return GitHubContext {
                available: false,
                cli_present,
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
                issues: Vec::new(),
                issues_truncated: false,
                runs_error: None,
                issues_error: None,
                workflow_runs: Vec::new(),
                runs_truncated: false,
                releases: Vec::new(),
                releases_truncated: false,
                releases_error: None,
                error: Some("No GitHub remote configured".into()),
                warnings: Vec::new(),
                remotes: Vec::new(),
                forge_kind: forge::ForgeKind::GitHub,
                capabilities: forge::ForgeCapabilities::github(),
            };
        }
        Err(e) => {
            return GitHubContext {
                available: false,
                cli_present,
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
                issues: Vec::new(),
                issues_truncated: false,
                runs_error: None,
                issues_error: None,
                workflow_runs: Vec::new(),
                runs_truncated: false,
                releases: Vec::new(),
                releases_truncated: false,
                releases_error: None,
                error: Some(e.into_message()),
                warnings: Vec::new(),
                remotes: Vec::new(),
                forge_kind: forge::ForgeKind::GitHub,
                capabilities: forge::ForgeCapabilities::github(),
            };
        }
    };

    if let Some(reason) = gh_unavailable_reason(&gh) {
        return GitHubContext {
            available: false,
            cli_present,
            host: remote.host.clone(),
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            html_url: remote.html_url(),
            remote_name,
            viewer_login: None,
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_end_cursor: None,
            prs_total_count: None,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            runs_error: None,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: Some(reason),
            warnings: Vec::new(),
            remotes: Vec::new(),
            forge_kind: forge::ForgeKind::GitHub,
            capabilities: forge::ForgeCapabilities::github(),
        };
    }

    let (
        (issues, issues_truncated, issues_error),
        (releases, releases_truncated, releases_error),
        pr_outcome,
        run_outcome,
        viewer,
    ) = std::thread::scope(|s| {
        let issues_handle = s.spawn(|| match list_issues(&remote) {
            Ok((issues, truncated)) => (issues, truncated, None),
            Err(error) => (Vec::new(), false, Some(error)),
        });
        let releases_handle = s.spawn(|| match list_releases(&remote) {
            Ok((releases, truncated)) => (releases, truncated, None),
            Err(error) => (Vec::new(), false, Some(error)),
        });
        let pr_handle =
            s.spawn(|| list_pull_requests_page(&remote, PrState::Open, None, PR_PAGE_DEFAULT_SIZE));
        let runs_handle = s.spawn(|| list_workflow_runs(&remote));
        let viewer_handle = s.spawn(|| viewer_login(&remote));

        (
            issues_handle
                .join()
                .unwrap_or_else(|_| (Vec::new(), false, Some("thread panic".into()))),
            releases_handle
                .join()
                .unwrap_or_else(|_| (Vec::new(), false, Some("thread panic".into()))),
            pr_handle
                .join()
                .unwrap_or_else(|_| Err("thread panic".into())),
            runs_handle
                .join()
                .unwrap_or_else(|_| Err("thread panic".into())),
            viewer_handle.join().unwrap_or(None),
        )
    });

    GitHubContext {
        remote_name,
        ..assemble_github_context(
            remote,
            (issues, issues_truncated, issues_error),
            (releases, releases_truncated, releases_error),
            pr_outcome,
            run_outcome,
            viewer,
        )
    }
}

type ListingOutcome<T> = Result<(Vec<T>, bool), CommandError>;

/// Folds the four section listings into one context. Pure, so the degradation
/// rules are testable without spawning `gh`.
fn assemble_github_context(
    remote: GitHubRepoRef,
    (issues, issues_truncated, issues_error): (Vec<IssueInfo>, bool, Option<CommandError>),
    (releases, releases_truncated, releases_error): (Vec<ReleaseInfo>, bool, Option<CommandError>),
    pr_outcome: Result<PullRequestPage, CommandError>,
    run_outcome: ListingOutcome<WorkflowRunInfo>,
    viewer: Option<String>,
) -> GitHubContext {
    let html_url = remote.html_url();
    // Degrade each section independently: a fetch/parse failure keeps the
    // repository facts and carries its reason in both the structured field
    // and `warnings`, never masquerading as an empty-but-complete list.
    let (pull_requests, prs_truncated, prs_end_cursor, prs_total_count, pr_error) = match pr_outcome
    {
        Ok(page) => (
            page.pull_requests,
            page.has_next_page,
            page.end_cursor,
            page.total_count,
            None,
        ),
        Err(e) => (Vec::new(), false, None, None, Some(e)),
    };
    let (workflow_runs, runs_truncated, runs_error) = match run_outcome {
        Ok((runs, truncated)) => (runs, truncated, None),
        Err(e) => (Vec::new(), false, Some(e)),
    };

    // When every listing failed together — the classic expired-token or
    // rate-limit signature — "four empty sections plus warnings" would
    // understate the situation: report the context itself as unavailable.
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
        if let Some(ref issue_error) = issues_error {
            warnings.push(format!(
                "Issue listing failed: {issue_error}",
                issue_error = issue_error.message()
            ));
        }
        if let Some(ref release_error) = releases_error {
            warnings.push(format!(
                "Release listing failed: {release_error}",
                release_error = release_error.message()
            ));
        }
        if let Some(ref run_error) = runs_error {
            warnings.push(format!(
                "Workflow run listing failed: {run_error}",
                run_error = run_error.message()
            ));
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
        viewer_login: viewer,
        pull_requests,
        prs_truncated,
        prs_end_cursor,
        prs_total_count,
        prs_error: pr_error.map(CommandError::into_message),
        issues,
        issues_truncated,
        issues_error: issues_error.map(CommandError::into_message),
        workflow_runs,
        runs_error: runs_error.map(CommandError::into_message),
        runs_truncated,
        releases,
        releases_truncated,
        releases_error: releases_error.map(CommandError::into_message),
        error: error.map(CommandError::into_message),
        warnings,
        remotes: Vec::new(),
        forge_kind: forge::ForgeKind::GitHub,
        capabilities: forge::ForgeCapabilities::github(),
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
                author: None,
            },
            GhReview {
                submitted_at: Some("2026-03-01T09:00:00Z".into()),
                state: Some("COMMENTED".into()),
                author: None,
            },
        ]);
        assert_eq!(earliest_review(&reviews, "author"), "2026-03-01T09:00:00Z");
    }

    #[test]
    fn earliest_review_ignores_pending_reviews() {
        // A PENDING review has not been submitted; counting it would report a
        // pull request as reviewed when nobody has looked at it.
        let reviews = Some(vec![
            GhReview {
                submitted_at: Some("2026-01-01T00:00:00Z".into()),
                state: Some("pending".into()),
                author: None,
            },
            GhReview {
                submitted_at: Some("2026-03-05T00:00:00Z".into()),
                state: Some("APPROVED".into()),
                author: None,
            },
        ]);
        assert_eq!(earliest_review(&reviews, "author"), "2026-03-05T00:00:00Z");
    }

    #[test]
    fn earliest_review_is_empty_when_there_is_none() {
        assert_eq!(earliest_review(&None, "author"), "");
        assert_eq!(earliest_review(&Some(vec![]), "author"), "");
        // An entry with no timestamp must not become an empty-string "review".
        let missing = Some(vec![GhReview {
            submitted_at: None,
            state: Some("APPROVED".into()),
            author: None,
        }]);
        assert_eq!(earliest_review(&missing, "author"), "");
    }

    #[test]
    fn earliest_review_skips_the_authors_own_entries() {
        let review = |login: Option<&str>, at: &str| GhReview {
            submitted_at: Some(at.into()),
            state: Some("COMMENTED".into()),
            author: login.map(|login| GhAuthor {
                login: login.into(),
            }),
        };
        // Replying to your own pull request is not a review of it.
        let own = Some(vec![review(Some("Octo"), "2026-03-01T00:00:00Z")]);
        assert_eq!(earliest_review(&own, "octo"), "");
        let bot = Some(vec![review(Some("renovate"), "2026-03-01T00:00:00Z")]);
        assert_eq!(earliest_review(&bot, "app/renovate"), "");

        let both = Some(vec![
            review(Some("octo"), "2026-03-01T00:00:00Z"),
            review(Some("hubot"), "2026-03-02T00:00:00Z"),
        ]);
        assert_eq!(earliest_review(&both, "octo"), "2026-03-02T00:00:00Z");

        // Two accounts gh did not name are not one account.
        let unnamed = Some(vec![review(Some(""), "2026-03-03T00:00:00Z")]);
        assert_eq!(earliest_review(&unnamed, ""), "2026-03-03T00:00:00Z");
        let nobody = Some(vec![review(None, "2026-03-04T00:00:00Z")]);
        assert_eq!(earliest_review(&nobody, "octo"), "2026-03-04T00:00:00Z");
    }

    #[test]
    fn a_listing_carries_the_author_and_the_size_of_each_pull_request() {
        let raw = serde_json::json!([
            {
                "number": 5, "title": "Add search", "state": "OPEN",
                "headRefName": "feat/search", "baseRefName": "main",
                "url": "https://github.com/acme/repo/pull/5",
                "statusCheckRollup": [],
                "author": { "login": "octo", "is_bot": false },
                "additions": 12, "deletions": 3, "changedFiles": 2,
                "reviews": [
                    { "author": { "login": "octo" }, "state": "COMMENTED",
                      "submittedAt": "2026-03-01T00:00:00Z" }
                ]
            },
            {
                "number": 6, "title": "No author", "state": "OPEN",
                "headRefName": "x", "baseRefName": "main", "url": "",
                "statusCheckRollup": null, "author": { "is_bot": true, "login": "app/" }
            }
        ]);
        let (prs, _) = parse_pr_list(raw.to_string().as_bytes(), 50).unwrap();
        assert_eq!(prs[0].author, "octo");
        assert_eq!(
            (prs[0].additions, prs[0].deletions, prs[0].changed_files),
            (Some(12), Some(3), Some(2))
        );
        assert_eq!(prs[0].first_review_at, "");
        // A size gh did not give is left off the wire, never sent as zero.
        assert_eq!(prs[1].author, "");
        let wire = serde_json::to_value(&prs[1]).unwrap();
        assert!(wire.get("additions").is_none(), "{wire}");
    }

    #[test]
    fn parse_check_runs_extracts_workflow_run_id_and_is_actions_job() {
        let rollup = Some(serde_json::json!([
            {
                "__typename": "CheckRun",
                "name": "cargo test",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "workflowName": "CI",
                "detailsUrl": "https://github.com/acme/repo/actions/runs/555111/job/999222"
            },
            {
                "__typename": "CheckRun",
                "name": "codecov/patch",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "databaseId": 777333,
                "detailsUrl": "https://app.codecov.io/gh/acme/repo/pull/42"
            },
            {
                "__typename": "CheckRun",
                "name": "external-github-check",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "detailsUrl": "https://github.com/acme/repo/runs/888444"
            },
            {
                "__typename": "StatusContext",
                "context": "ci/jenkins",
                "state": "PENDING",
                "targetUrl": "https://github.com/acme/repo/actions/runs/111/job/222"
            }
        ]));
        let checks = parse_check_runs(&rollup);
        assert_eq!(checks.len(), 4);

        assert_eq!(checks[0].check_run_id, Some(999222));
        assert_eq!(checks[0].workflow_run_id, Some(555111));
        assert!(checks[0].is_actions_job);

        assert_eq!(checks[1].check_run_id, Some(777333));
        assert_eq!(checks[1].workflow_run_id, None);
        assert!(!checks[1].is_actions_job);

        assert_eq!(checks[2].check_run_id, Some(888444));
        assert_eq!(checks[2].workflow_run_id, None);
        assert!(!checks[2].is_actions_job);

        assert_eq!(checks[3].check_run_id, None);
        assert_eq!(checks[3].workflow_run_id, None);
        assert!(!checks[3].is_actions_job);
    }

    #[test]
    fn a_third_party_status_url_is_not_a_check_run() {
        let rollup = Some(serde_json::json!([
            { "__typename": "StatusContext", "context": "ci/other", "state": "SUCCESS",
              "targetUrl": "https://ci.example/projects/x/runs/1234" },
            { "__typename": "StatusContext", "context": "ci/on-github", "state": "SUCCESS",
              "targetUrl": "https://github.com/acme/repo/runs/77" },
            { "context": "untyped", "state": "SUCCESS",
              "targetUrl": "https://github.com/acme/repo/runs/78" },
            { "__typename": "CheckRun", "name": "app", "status": "COMPLETED",
              "conclusion": "SUCCESS", "detailsUrl": "https://ci.example/runs/9" },
            { "__typename": "CheckRun", "name": "actions", "status": "COMPLETED",
              "conclusion": "SUCCESS", "detailsUrl": "https://github.com/acme/repo/runs/79" }
        ]));
        let ids: Vec<_> = parse_check_runs(&rollup)
            .into_iter()
            .map(|check| check.check_run_id)
            .collect();
        assert_eq!(ids, [None, None, None, None, Some(79)]);
        assert_eq!(
            extract_check_run_id_from_url("https://github.com.evil.example/a/b/runs/5"),
            None
        );
    }

    #[test]
    fn a_long_annotation_keeps_its_beginning_and_says_it_was_cut() {
        let message = format!("error[E0308]: mismatched types\n{}", "é".repeat(4096));
        let raw = serde_json::json!([{ "path": "a.rs", "message": message }]);
        let report = parse_check_run_annotations(1, raw.to_string().as_bytes()).unwrap();
        let shown = &report.annotations[0].message;
        assert!(shown.starts_with("error[E0308]: mismatched types\n"));
        assert!(shown.ends_with(ANNOTATION_CUT_NOTE));
        assert!(shown.len() <= MAX_ANNOTATION_MESSAGE_BYTES + ANNOTATION_CUT_NOTE.len());

        let short = parse_check_run_annotations(1, br#"[{"message":"short"}]"#).unwrap();
        assert_eq!(short.annotations[0].message, "short");
    }

    #[test]
    fn a_body_keeps_its_joining_controls_and_a_title_does_not() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let persian = "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}";
        let body = format!("{family} {persian}\u{200B}\u{202E}\u{FEFF}\u{E0041}");
        let raw = serde_json::json!({
            "number": 7, "title": family, "state": "OPEN", "url": "", "body": body,
            "createdAt": "2026-03-01T00:00:00Z", "updatedAt": "2026-03-02T00:00:00Z"
        });
        let detail = parse_pr_view(raw.to_string().as_bytes()).unwrap();
        assert_eq!(detail.body, format!("{family} {persian}"));
        assert_eq!(detail.title, "\u{1F468}\u{1F469}\u{1F467}");
        assert_eq!(detail.created_at, "2026-03-01T00:00:00Z");
        assert_eq!(detail.updated_at, "2026-03-02T00:00:00Z");
    }

    #[test]
    fn a_diff_names_its_head_only_when_gh_gave_one() {
        assert_eq!(
            pr_head_leading_args("42"),
            ["pr", "view", "42", "--json", "headRefOid"]
        );
        let oid = "a".repeat(40);
        let reply = format!(r#"{{"headRefOid":"{oid}"}}"#);
        assert_eq!(parse_pr_head_oid(reply.as_bytes()), oid);
        for unusable in ["", "[]", r#"{"headRefOid":""}"#, r#"{"headRefOid":"main"}"#] {
            assert_eq!(parse_pr_head_oid(unusable.as_bytes()), "", "{unusable}");
        }
        assert_eq!(parse_pr_diff(42, "diff").head_oid, "");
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
        let pr_page = pr_outcome.map(|(pull_requests, has_next_page)| PullRequestPage {
            pull_requests,
            has_next_page,
            end_cursor: None,
            total_count: None,
            state: PrState::Open,
        });
        assemble_github_context(
            assembly_remote(),
            (Vec::new(), false, issues_error),
            (Vec::new(), false, None),
            pr_page,
            Ok((Vec::new(), false)),
            Some("ada".into()),
        )
    }

    #[test]
    fn assignees_are_read_from_both_listings_and_may_be_absent() {
        let row = |assignees: serde_json::Value| {
            serde_json::json!([{"number": 1, "title": "t", "state": "OPEN", "url": "u",
                "headRefName": "f", "baseRefName": "main", "assignees": assignees}])
            .to_string()
        };
        let named =
            row(serde_json::json!([{"id": "U_1", "login": "ada", "name": "Ada"}, {"login": ""}]));
        let (prs, _) = parse_pr_list(named.as_bytes(), 50).unwrap();
        let (issues, _) = parse_issue_list(named.as_bytes(), 50).unwrap();
        assert_eq!(prs[0].assignees, ["ada"]);
        assert_eq!(issues[0].assignees, ["ada"]);
        let none = row(serde_json::Value::Null);
        assert!(parse_pr_list(none.as_bytes(), 50).unwrap().0[0]
            .assignees
            .is_empty());
        assert!(parse_issue_list(none.as_bytes(), 50).unwrap().0[0]
            .assignees
            .is_empty());
    }

    #[test]
    fn an_unreadable_signed_in_account_is_none_and_not_a_warning() {
        assert_eq!(
            parse_viewer_login(br#"{"login":"ada","id":1}"#).as_deref(),
            Some("ada")
        );
        for bad in [
            &b""[..],
            b"{}",
            br#"{"login":" "}"#,
            br#"{"message":"Resource not accessible"}"#,
        ] {
            assert_eq!(parse_viewer_login(bad), None);
        }
        let ctx = assemble_github_context(
            assembly_remote(),
            (Vec::new(), false, None),
            (Vec::new(), false, None),
            Ok(PullRequestPage {
                pull_requests: Vec::new(),
                has_next_page: false,
                end_cursor: None,
                total_count: None,
                state: PrState::Open,
            }),
            Ok((Vec::new(), false)),
            None,
        );
        assert!(ctx.available && ctx.warnings.is_empty());
        assert_eq!(ctx.viewer_login, None);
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

    #[test]
    fn the_default_remote_is_set_with_the_repository_gh_expects() {
        assert_eq!(
            default_repo_argv(&acme()),
            ["gh", "repo", "set-default", "acme/gitpulse"]
        );
        let ghes = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "acme".into(),
            name: "alpha".into(),
        };
        assert_eq!(default_repo_argv(&ghes)[3], "acme.ghe.com/acme/alpha");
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

    /// A second GitHub account is usually an alias in `~/.ssh/config`. Git
    /// follows it, so the selection must too, without ever following it for a
    /// URL that ssh does not carry.
    #[test]
    fn an_ssh_host_alias_resolves_to_the_github_host_it_names() {
        let resolve = |host: &str| match host {
            "github-work" | "github.com_work" | "work.github.com" => Some("github.com".to_string()),
            "ghes" => Some("git.corp.example".to_string()),
            "github.com" => panic!("github.com is never looked up"),
            _ => None,
        };
        let pick = |url: &str| {
            pick_named_github_remote_with(&format!("origin\t{url} (fetch)\n"), &resolve)
                .map(|named| named.github.html_url())
        };
        for url in [
            "git@github-work:acme/x.git",
            "git@github.com_work:acme/x.git",
            "git@work.github.com:acme/x.git",
            "ssh://git@github-work:22/acme/x",
            "git@github.com:acme/x.git",
        ] {
            assert_eq!(
                pick(url).as_deref(),
                Some("https://github.com/acme/x"),
                "{url}"
            );
        }
        for url in [
            "https://github-work/acme/x.git",
            "git://github-work/acme/x.git",
            "git@ghes:acme/x.git",
            "git@unknown:acme/x.git",
        ] {
            assert_eq!(pick(url), None, "{url}");
        }
        assert_eq!(
            pick("git@acme.ghe.com:o/r.git").as_deref(),
            Some("https://acme.ghe.com/o/r")
        );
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

        // Origin preference among multiple GitHub remotes still holds.
        let two = "upstream\thttps://github.com/a/up.git (fetch)\n\
                   upstream\thttps://github.com/a/up.git (push)\n\
                   origin\thttps://github.com/b/origin-repo.git (fetch)\n\
                   origin\thttps://github.com/b/origin-repo.git (push)\n";
        assert_eq!(pick_github_remote(two).unwrap().slug(), "b/origin-repo");

        // Degenerate lines are skipped, not fatal.
        let messy = "\nnot-a-remote-line\n\n\
                     origin\tgit@github.com:o/r.git (fetch)\n";
        assert_eq!(pick_github_remote(messy).unwrap().slug(), "o/r");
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

    /// Regression: an unrecognized state used to fall through as passing, and a
    /// JSON `null` conclusion hid the `status` that says the run is in flight.
    #[test]
    fn unrecognized_and_null_check_states_fail_closed() {
        let bogus = Some(serde_json::json!([{"status": "COMPLETED", "conclusion": "BOGUS_STATE"}]));
        assert_eq!(summarize_checks(&bogus), "unknown");
        let bogus_beside_pass = Some(serde_json::json!([
            {"conclusion": "SUCCESS"},
            {"state": "MYSTERY"}
        ]));
        assert_eq!(summarize_checks(&bogus_beside_pass), "unknown");
        let in_progress = Some(serde_json::json!([{"status": "IN_PROGRESS", "conclusion": null}]));
        assert_eq!(summarize_checks(&in_progress), "pending");
        let requested = Some(serde_json::json!([{"status": "REQUESTED", "conclusion": null}]));
        assert_eq!(summarize_checks(&requested), "pending");
        let all_null = Some(serde_json::json!([{"status": null, "conclusion": null}]));
        assert_eq!(summarize_checks(&all_null), "unknown");
        for conclusion in [serde_json::Value::Null, serde_json::json!("")] {
            let ended = Some(serde_json::json!([
                {"status": "COMPLETED", "conclusion": conclusion},
                {"status": "COMPLETED", "conclusion": "SUCCESS"}
            ]));
            assert_eq!(summarize_checks(&ended), "unknown", "{conclusion}");
        }
        let skipped_neutral = Some(serde_json::json!([
            {"status": "COMPLETED", "conclusion": "SKIPPED"},
            {"status": "COMPLETED", "conclusion": "NEUTRAL"},
            {"status": "COMPLETED", "conclusion": "SUCCESS"}
        ]));
        assert_eq!(summarize_checks(&skipped_neutral), "success");
    }

    /// The list of checks and the summary above it read the same states the same way.
    #[test]
    fn a_completed_check_with_no_conclusion_is_not_a_pass() {
        let bucket = |check: serde_json::Value| {
            parse_check_runs(&Some(serde_json::json!([check])))[0]
                .bucket
                .clone()
        };
        for conclusion in [
            serde_json::Value::Null,
            serde_json::json!(""),
            serde_json::json!(" "),
        ] {
            let check = serde_json::json!({"status": "COMPLETED", "conclusion": conclusion});
            assert_eq!(bucket(check), "unknown", "{conclusion}");
        }
        for (check, expected) in [
            (
                serde_json::json!({"status": "COMPLETED", "conclusion": "SUCCESS"}),
                "pass",
            ),
            (serde_json::json!({"state": "SUCCESS"}), "pass"),
            (
                serde_json::json!({"status": "COMPLETED", "conclusion": "NEUTRAL"}),
                "skipping",
            ),
            (
                serde_json::json!({"status": "COMPLETED", "conclusion": "STALE"}),
                "fail",
            ),
            (
                serde_json::json!({"status": "IN_PROGRESS", "conclusion": ""}),
                "pending",
            ),
            (
                serde_json::json!({"status": "COMPLETED", "conclusion": "NEW"}),
                "unknown",
            ),
        ] {
            assert_eq!(bucket(check.clone()), expected, "{check}");
        }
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

    pub(super) fn acme() -> GitHubRepoRef {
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
            override_preflight: false,
            override_reason: None,
            head: None,
            head_remote: None,
            reviewers: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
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
        let changes = PrAction::Review {
            number: 12,
            verdict: PrReviewVerdict::RequestChanges,
            body: "-- not a flag".into(),
            commit_id: None,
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
            override_preflight: false,
            override_reason: None,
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
        let comment = PrAction::Comment {
            number: 1880,
            body: "Looks good to me!".into(),
        };
        assert_eq!(
            pr_action_argv(&acme(), &comment, None).unwrap(),
            [
                "gh",
                "pr",
                "comment",
                "1880",
                "--body",
                "Looks good to me!",
                "--repo",
                "acme/gitpulse"
            ]
        );
        assert_eq!(
            pr_edit_body_argv(&acme(), 1880, "- [x] Done").unwrap(),
            [
                "gh",
                "pr",
                "edit",
                "1880",
                "--body",
                "- [x] Done",
                "--repo",
                "acme/gitpulse"
            ]
        );
    }

    #[test]
    fn pr_action_argv_uses_explicit_head_on_create_and_renders_edit_base_and_body() {
        let create_on = |head: &str| PrAction::Create {
            title: "Stack part 2".into(),
            body: "<!-- waylode:stack -->\n<!-- /waylode:stack -->".into(),
            base: "feat/b1".into(),
            head: Some(head.into()),
            head_remote: None,
            draft: false,
            override_preflight: false,
            override_reason: None,
            reviewers: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
        };
        let create_explicit = create_on("feat/b2");
        assert_eq!(
            pr_action_argv(&acme(), &create_explicit, Some("main")).unwrap(),
            [
                "gh",
                "pr",
                "create",
                "--title",
                "Stack part 2",
                "--body",
                "<!-- waylode:stack -->\n<!-- /waylode:stack -->",
                "--base",
                "feat/b1",
                "--head",
                "feat/b2",
                "--repo",
                "acme/gitpulse"
            ]
        );
        // Even with detached HEAD (head_branch = None), explicit head succeeds.
        assert_eq!(
            pr_action_argv(&acme(), &create_explicit, None).unwrap(),
            pr_action_argv(&acme(), &create_explicit, Some("main")).unwrap()
        );
        // Explicit head is validated against ref rules and base equality.
        assert!(pr_action_argv(&acme(), &create_on("-evil"), None).is_err());
        assert!(pr_action_argv(&acme(), &create_on("feat/b1"), None).is_err());

        let edit_base = PrAction::Edit {
            number: 42,
            title: None,
            body: None,
            expected_body: None,
            base: Some("feat/b1".into()),
        };
        assert_eq!(
            pr_action_argv(&acme(), &edit_base, None).unwrap(),
            [
                "gh",
                "pr",
                "edit",
                "42",
                "--base",
                "feat/b1",
                "--repo",
                "acme/gitpulse"
            ]
        );

        let edit_body = PrAction::Edit {
            number: 42,
            title: None,
            body: Some("<!-- waylode:stack -->\nUpdated\n<!-- /waylode:stack -->".into()),
            expected_body: Some("old".into()),
            base: None,
        };
        assert_eq!(
            pr_action_argv(&acme(), &edit_body, None).unwrap(),
            [
                "gh",
                "pr",
                "edit",
                "42",
                "--body",
                "<!-- waylode:stack -->\nUpdated\n<!-- /waylode:stack -->",
                "--repo",
                "acme/gitpulse"
            ]
        );
    }

    #[test]
    fn pr_action_argv_renders_the_lifecycle_actions_exactly() {
        let edit = |title: Option<&str>, body: Option<&str>, base: Option<&str>| PrAction::Edit {
            number: 12,
            title: title.map(String::from),
            body: body.map(String::from),
            expected_body: body.map(|_| "Before".to_string()),
            base: base.map(String::from),
        };
        for (action, expected) in [
            (
                PrAction::Ready {
                    number: 12,
                    undo: false,
                },
                vec!["ready", "12"],
            ),
            (
                PrAction::Ready {
                    number: 12,
                    undo: true,
                },
                vec!["ready", "12", "--undo"],
            ),
            (PrAction::Close { number: 12 }, vec!["close", "12"]),
            (PrAction::Reopen { number: 12 }, vec!["reopen", "12"]),
            (
                PrAction::UpdateBranch {
                    number: 12,
                    rebase: false,
                },
                vec!["update-branch", "12"],
            ),
            (
                PrAction::UpdateBranch {
                    number: 12,
                    rebase: true,
                },
                vec!["update-branch", "12", "--rebase"],
            ),
            (
                edit(None, None, Some("feat/base")),
                vec!["edit", "12", "--base", "feat/base"],
            ),
            (
                edit(Some(" New title "), Some("-- not a flag"), None),
                vec![
                    "edit",
                    "12",
                    "--title",
                    "New title",
                    "--body",
                    "-- not a flag",
                ],
            ),
            (
                PrAction::EnableAutoMerge {
                    number: 12,
                    method: PrMergeMethod::Squash,
                    head_oid: "a".repeat(40),
                    override_preflight: false,
                    override_reason: None,
                },
                vec![
                    "merge",
                    "12",
                    "--auto",
                    "--squash",
                    "--match-head-commit",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ],
            ),
            (
                PrAction::DisableAutoMerge { number: 12 },
                vec!["merge", "12", "--disable-auto"],
            ),
        ] {
            let mut wanted = vec!["gh", "pr"];
            wanted.extend(expected);
            wanted.extend(["--repo", "acme/gitpulse"]);
            let argv = pr_action_argv(&acme(), &action, None).unwrap();
            assert_eq!(argv, wanted);
            assert!(!validate_pr_action_argv(&argv, false).unwrap());
            assert!(pr_action_stdin(&action).unwrap().is_none());
        }
        for refused in [
            edit(None, None, None),
            edit(Some("  "), None, None),
            edit(None, Some("x\u{0007}"), None),
            edit(None, None, Some("-evil")),
            PrAction::Edit {
                number: 12,
                title: None,
                body: Some("After".into()),
                expected_body: None,
                base: None,
            },
            PrAction::Ready {
                number: 0,
                undo: false,
            },
            PrAction::Close { number: 0 },
            PrAction::Reopen { number: 0 },
            PrAction::UpdateBranch {
                number: 0,
                rebase: false,
            },
            PrAction::DisableAutoMerge { number: 0 },
            PrAction::EnableAutoMerge {
                number: 0,
                method: PrMergeMethod::Squash,
                head_oid: "a".repeat(40),
                override_preflight: false,
                override_reason: None,
            },
            PrAction::EnableAutoMerge {
                number: 12,
                method: PrMergeMethod::Merge,
                head_oid: String::new(),
                override_preflight: false,
                override_reason: None,
            },
        ] {
            assert!(
                pr_action_argv(&acme(), &refused, None).is_err(),
                "{refused:?}"
            );
        }
    }

    /// GitHub refuses the whole query when it declares a variable nobody sends.
    #[test]
    fn the_branch_protection_query_declares_only_variables_that_are_sent() {
        let query = build_pr_branch_protection_query(7);
        let args = gh_graphql_args(&acme(), &query);
        let declared = query.split_once('(').unwrap().1.split_once(')').unwrap().0;
        for variable in declared.split(',') {
            let name = variable.trim().trim_start_matches('$');
            let name = name.split_once(':').unwrap().0;
            assert!(
                args.iter().any(|arg| arg.starts_with(&format!("{name}="))),
                "${name} is declared and never sent: {args:?}"
            );
        }
    }

    #[test]
    fn parse_pr_branch_protection_graphql_parses_rules_and_degrades_gracefully() {
        let full = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "latestOpinionatedReviews": {
                            "nodes": [
                                { "state": "APPROVED" },
                                { "state": "CHANGES_REQUESTED" }
                            ]
                        },
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                { "isResolved": false },
                                { "isResolved": true }
                            ]
                        },
                        "baseRef": {
                            "branchProtectionRule": {
                                "requiredApprovingReviewCount": 2,
                                "requiresCodeOwnerReviews": true,
                                "requiresConversationResolution": true,
                                "requiresStatusChecks": true,
                                "requiredStatusCheckContexts": ["CI / test", "lint"]
                            }
                        }
                    }
                }
            }
        });
        let parsed = parse_pr_branch_protection_graphql(
            full.to_string().as_bytes(),
            "REVIEW_REQUIRED",
            "BLOCKED",
        );
        assert!(parsed.available);
        assert_eq!(parsed.required_checks, vec!["CI / test", "lint"]);
        assert_eq!(parsed.required_approving_review_count, Some(2));
        assert_eq!(parsed.approving_review_count, 1);
        assert_eq!(parsed.requires_code_owner_reviews, Some(true));
        assert_eq!(parsed.code_owner_approval_satisfied, Some(false));
        assert_eq!(parsed.requires_conversation_resolution, Some(true));
        assert_eq!(parsed.unresolved_thread_count, 1);
        assert!(!parsed.unresolved_threads_truncated);
        assert!(parsed.fallback_notice.is_none());

        // A pending required check also reads as BLOCKED: with the review decision
        // approved, no code owner's approval is missing.
        for (decision, satisfied) in [
            ("APPROVED", true),
            ("REVIEW_REQUIRED", false),
            ("CHANGES_REQUESTED", false),
            ("", false),
        ] {
            let summary = parse_pr_branch_protection_graphql(
                full.to_string().as_bytes(),
                decision,
                "BLOCKED",
            );
            assert_eq!(
                summary.code_owner_approval_satisfied,
                Some(satisfied),
                "{decision}"
            );
        }

        // Permission error on branchProtectionRule preserves thread counts and sets fallback notice.
        let partial = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "latestOpinionatedReviews": { "nodes": [] },
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [{ "isResolved": false }]
                        },
                        "baseRef": { "branchProtectionRule": null }
                    }
                }
            },
            "errors": [{ "type": "FORBIDDEN", "message": "Resource not accessible" }]
        });
        let degraded = parse_pr_branch_protection_graphql(
            partial.to_string().as_bytes(),
            "REVIEW_REQUIRED",
            "BLOCKED",
        );
        assert!(!degraded.available);
        assert_eq!(degraded.unresolved_thread_count, 1);
        assert!(degraded.fallback_notice.is_some());

        // An approver who comments later still counts: `latestReviews` holds the
        // comment, `latestOpinionatedReviews` the approval.
        assert!(build_pr_branch_protection_query(7)
            .contains("latestOpinionatedReviews(first: 50, writersOnly: true)"));
        let mut commented = full.clone();
        let pr = &mut commented["data"]["repository"]["pullRequest"];
        pr["latestReviews"] = serde_json::json!({ "nodes": [{ "state": "COMMENTED" }] });
        pr["latestOpinionatedReviews"] = serde_json::json!({ "nodes": [{ "state": "APPROVED" }] });
        pr["baseRef"]["branchProtectionRule"]["requiredApprovingReviewCount"] =
            serde_json::json!(1);
        let approved = parse_pr_branch_protection_graphql(
            commented.to_string().as_bytes(),
            "APPROVED",
            "CLEAN",
        );
        assert!(approved.available);
        assert_eq!(approved.approving_review_count, 1);
        assert_eq!(approved.approvals_missing("APPROVED"), None);

        // Reviews that could not be read are not zero approvals: GitHub's decision
        // stands in, and without one the requirement holds.
        commented["data"]["repository"]["pullRequest"]["latestOpinionatedReviews"] = Value::Null;
        let unread = parse_pr_branch_protection_graphql(
            commented.to_string().as_bytes(),
            "APPROVED",
            "CLEAN",
        );
        assert!(!unread.available);
        assert!(unread.fallback_notice.is_some());
        assert_eq!(unread.approvals_missing("APPROVED"), None);
        assert_eq!(unread.approvals_missing(""), Some(1));
        assert_eq!(unread.approvals_missing("REVIEW_REQUIRED"), Some(1));

        // Malformed payload degrades cleanly without panicking.
        let bad = parse_pr_branch_protection_graphql(b"not-json", "", "BLOCKED");
        assert!(!bad.available);
        assert!(bad.fallback_notice.is_some());
    }

    #[test]
    fn a_changed_pull_request_body_is_not_overwritten() {
        assert!(ensure_pr_body_unchanged("\u{202E}Before", "Before").is_ok());
        assert!(ensure_pr_body_unchanged("Edited meanwhile", "Before")
            .unwrap_err()
            .contains("Conflict"));
    }

    #[test]
    fn an_edited_pull_request_body_keeps_the_hidden_characters_around_the_edit() {
        // A joined emoji and a tag character on each side of the edit, and an
        // override that stays out.
        let coder = "\u{1F469}\u{200D}\u{1F4BB}\u{E0067}";
        let remote = format!("{coder} one\u{202E}\ntwo\nthree {coder}");
        let shown = sanitize_gh_body(&remote);
        assert_ne!(shown, remote);
        for (old, new) in [("two", "2"), ("two\n", ""), ("two", "two and a half")] {
            assert_eq!(
                merge_edited_pr_body(&remote, &shown, &shown.replace(old, new)).unwrap(),
                format!("{coder} one\ntwo\nthree {coder}").replace(old, new)
            );
        }
        // Half of an emoji taken away leaves nothing hidden behind.
        assert_eq!(
            merge_edited_pr_body(coder, &sanitize_gh_body(coder), "\u{1F469}").unwrap(),
            "\u{1F469}"
        );
        assert_eq!(
            merge_edited_pr_body(coder, &sanitize_gh_body(coder), "").unwrap(),
            ""
        );
        assert!(merge_edited_pr_body("Edited meanwhile", "Before", "After")
            .unwrap_err()
            .contains("Conflict"));
    }

    #[test]
    fn pr_action_argv_refuses_what_would_prompt_or_mislead() {
        let create = |title: &str, base: &str| PrAction::Create {
            title: title.into(),
            body: String::new(),
            base: base.into(),
            draft: false,
            override_preflight: false,
            override_reason: None,
            head: None,
            head_remote: None,
            reviewers: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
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
            commit_id: None,
            comments: Vec::new(),
        };
        assert!(pr_action_argv(&acme(), &comment, None)
            .unwrap_err()
            .contains("needs a body"));
        // A fork's branch is named with its owner; nothing else gets a colon.
        let from_fork = pr_action_argv(&acme(), &create("t", "main"), Some("me:main")).unwrap();
        assert!(from_fork
            .windows(2)
            .any(|pair| pair == ["--head", "me:main"]));
        for head in [":main", "a/b:main", "me:", "me:a:b", "-x:main"] {
            assert!(
                pr_action_argv(&acme(), &create("t", "main"), Some(head)).is_err(),
                "{head}"
            );
        }
        let zero = PrAction::Review {
            number: 0,
            verdict: PrReviewVerdict::Approve,
            body: String::new(),
            commit_id: None,
            comments: Vec::new(),
        };
        assert!(pr_action_argv(&acme(), &zero, None).is_err());
        for head_oid in ["", "HEAD", &"g".repeat(40), &"a".repeat(39)] {
            let merge = PrAction::Merge {
                number: 1,
                method: PrMergeMethod::Merge,
                delete_branch: false,
                head_oid: head_oid.to_string(),
                override_preflight: false,
                override_reason: None,
            };
            assert!(
                pr_action_argv(&acme(), &merge, None).is_err(),
                "{head_oid:?}"
            );
        }
        // Standalone comment validation.
        assert!(pr_action_argv(
            &acme(),
            &PrAction::Comment {
                number: 0,
                body: "hello".into()
            },
            None
        )
        .is_err());
        assert!(pr_action_argv(
            &acme(),
            &PrAction::Comment {
                number: 12,
                body: "   \n\t ".into()
            },
            None
        )
        .unwrap_err()
        .contains("needs a body"));
        assert!(pr_action_argv(
            &acme(),
            &PrAction::Comment {
                number: 12,
                body: "bad\u{202E}bidi".into()
            },
            None
        )
        .is_err());
        assert!(pr_edit_body_argv(&acme(), 0, "- [x] a").is_err());
        assert!(pr_edit_body_argv(&acme(), 12, "x\u{0007}").is_err());
        // The issue messages kept their wording through the generalization.
        assert_eq!(
            validate_issue_payload("", "", &[]).unwrap_err(),
            "Issue title must not be empty"
        );
        assert!(run_pr_action("/nonexistent", &["gh".into(), "issue".into()], None).is_err());
    }

    fn approval(commit_id: Option<&str>) -> PrAction {
        PrAction::Review {
            number: 12,
            verdict: PrReviewVerdict::Approve,
            body: String::new(),
            commit_id: commit_id.map(String::from),
            comments: Vec::new(),
        }
    }

    /// What the gate reads says what the review does and where, and agrees
    /// with what is sent.
    #[test]
    fn a_review_sent_through_the_api_is_judged_as_the_gh_review_it_means() {
        let inline = PrReviewComment {
            path: "src/a.rs".into(),
            line: 1,
            side: PrReviewCommentSide::Right,
            body: "here".into(),
            start_line: None,
            start_side: None,
        };
        for (verdict, flag, event) in [
            (PrReviewVerdict::Approve, "--approve", "APPROVE"),
            (
                PrReviewVerdict::RequestChanges,
                "--request-changes",
                "REQUEST_CHANGES",
            ),
            (PrReviewVerdict::Comment, "--comment", "COMMENT"),
        ] {
            let action = PrAction::Review {
                number: 12,
                verdict,
                body: "Why".into(),
                commit_id: Some("b".repeat(40)),
                comments: vec![inline.clone()],
            };
            let run = pr_action_argv(&acme(), &action, None).unwrap();
            assert_eq!(run[1], "api");
            assert!(run.contains(&"repos/acme/gitpulse/pulls/12/reviews".to_string()));
            let payload: serde_json::Value =
                serde_json::from_slice(&pr_action_stdin(&action).unwrap().unwrap()).unwrap();
            assert_eq!(payload["event"], event);
            assert_eq!(
                pr_action_judged_argv(&acme(), &action, &run),
                [
                    "gh",
                    "pr",
                    "review",
                    "12",
                    flag,
                    "--body",
                    "Why",
                    "--repo",
                    "acme/gitpulse"
                ]
            );
        }
        let close = PrAction::Close { number: 12 };
        let run = pr_action_argv(&acme(), &close, None).unwrap();
        assert_eq!(pr_action_judged_argv(&acme(), &close, &run), run);
    }

    #[test]
    fn a_review_counts_only_when_github_answers_with_it() {
        let oid = "b".repeat(40);
        let sent = serde_json::to_vec(&serde_json::json!({ "event": "APPROVE", "commit_id": oid }))
            .unwrap();
        let answer = |value: serde_json::Value| {
            posted_review_url(&sent, value.to_string().as_bytes())
                .map_err(CommandError::into_message)
        };
        assert_eq!(
            answer(serde_json::json!({ "state": "APPROVED", "commit_id": oid, "html_url": "u" })),
            Ok("u".to_string())
        );
        for unconfirmed in [
            // What a redirected POST replayed as a GET answers.
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!({ "state": "PENDING", "commit_id": oid }),
            serde_json::json!({ "state": "APPROVED", "commit_id": "c".repeat(40) }),
        ] {
            let refused = answer(unconfirmed).unwrap_err();
            assert!(
                refused.contains("can't confirm it was recorded"),
                "{refused}"
            );
        }
        let changes =
            serde_json::to_vec(&serde_json::json!({ "event": "REQUEST_CHANGES" })).unwrap();
        assert!(posted_review_url(&changes, br#"{"state":"CHANGES_REQUESTED"}"#).is_ok());
        assert!(posted_review_url(&changes, b"[]").is_err());
    }

    #[test]
    fn a_refusal_of_either_line_refuses_the_review() {
        let action = PrAction::Review {
            number: 12,
            verdict: PrReviewVerdict::Approve,
            body: String::new(),
            commit_id: Some("b".repeat(40)),
            comments: Vec::new(),
        };
        let run = pr_action_argv(&acme(), &action, None).unwrap();
        let lines = pr_action_gate_lines(&acme(), &action, &run);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][..3], ["gh", "pr", "review"]);
        assert_eq!(lines[1], run);
        let allowed: PolicyVerdict = serde_json::from_value(serde_json::json!({
            "status": "allowed", "checked": true, "target": "", "rule": "", "severity": "",
            "reason": "", "demoted": "", "grant_id": "", "granted_by": "", "widened": "",
            "degraded": [], "task_id": "", "detail": "", "detail_code": ""
        }))
        .unwrap();
        for refused_line in ["pr", "api"] {
            let refused = judge_pr_action(&lines, |words| {
                if words[1] == refused_line {
                    Err("refused".to_string())
                } else {
                    Ok(allowed.clone())
                }
            });
            assert_eq!(refused.map(|_| ()), Err("refused".to_string()));
        }
    }

    #[test]
    fn an_approval_names_the_commit_through_the_reviews_api() {
        let oid = "b".repeat(40);
        let action = approval(Some(&oid));
        let argv = pr_action_argv(&acme(), &action, None).unwrap();
        assert_eq!(argv[..4], ["gh", "api", "--method", "POST"]);
        assert!(argv.contains(&"repos/acme/gitpulse/pulls/12/reviews".to_string()));
        let payload: serde_json::Value =
            serde_json::from_slice(&pr_action_stdin(&action).unwrap().expect("a payload")).unwrap();
        assert_eq!(
            payload,
            serde_json::json!({ "event": "APPROVE", "commit_id": oid })
        );
        assert!(validate_pr_action_argv(&argv, true).unwrap());
    }

    #[test]
    fn an_approval_without_a_full_commit_id_is_refused() {
        for commit_id in [None, Some(""), Some("abc1234"), Some("not-a-commit")] {
            let action = approval(commit_id);
            for refused in [
                pr_action_argv(&acme(), &action, None).map(|_| ()),
                pr_action_stdin(&action).map(|_| ()),
            ] {
                assert_eq!(
                    refused.unwrap_err().into_message(),
                    "Waylode needs the full id of the commit that was reviewed, and has none, so nothing was approved. Read the pull request again and retry.",
                    "{commit_id:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_approval_is_refused_once_the_head_has_moved() {
        let serial = crate::harness::sidecar::test_serial();
        let fixture = tempfile::TempDir::new().unwrap();
        let head = fixture.path().join("head.json");
        let bin = fixture.path().join("bin");
        crate::test_support::write_path_stub(
            &bin,
            "gh",
            &format!("#!/bin/sh\ncat {}\n", crate::test_support::sh_quote(&head)),
            "",
        );
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", crate::test_support::prepend_path_dir(&bin));
        let repo = github_remote_repo();
        let root = repo.path().to_str().unwrap();
        let shown = "b".repeat(40);
        let answer = |oid: &str| {
            std::fs::write(&head, format!("{{\"headRefOid\":\"{oid}\"}}")).unwrap();
            ensure_approval_head(root, &acme(), &approval(Some(&shown)))
                .map_err(CommandError::into_message)
        };
        assert_eq!(answer(&shown), Ok(()));
        assert_eq!(
            answer(&"c".repeat(40)).unwrap_err(),
            "The pull request's head is now ccccccc, not bbbbbbb, the commit that was reviewed, so nothing was approved. Read the new commits and approve again."
        );
        assert_eq!(
            answer("").unwrap_err(),
            "Couldn't read the pull request's current head commit, so nothing was approved. Try again."
        );
    }

    #[test]
    fn pr_action_batched_review_builds_gh_api_argv_and_json_payload() {
        let oid = "b".repeat(40);
        let action = PrAction::Review {
            number: 148,
            verdict: PrReviewVerdict::RequestChanges,
            body: String::new(),
            commit_id: Some(oid.clone()),
            comments: vec![
                PrReviewComment {
                    path: "src/auth.ts".into(),
                    line: 11,
                    side: PrReviewCommentSide::Right,
                    body: "Use typed DomainError here".into(),
                    start_line: None,
                    start_side: None,
                },
                PrReviewComment {
                    path: "src/auth.ts".into(),
                    line: 18,
                    side: PrReviewCommentSide::Left,
                    body: "Preserve null check".into(),
                    start_line: Some(15),
                    start_side: Some(PrReviewCommentSide::Left),
                },
            ],
        };
        let argv = pr_action_argv(&acme(), &action, None).unwrap();
        assert_eq!(
            argv,
            [
                "gh",
                "api",
                "--method",
                "POST",
                "-H",
                "Accept: application/vnd.github+json",
                "-H",
                "X-GitHub-Api-Version: 2022-11-28",
                "repos/acme/gitpulse/pulls/148/reviews",
                "--input",
                "-"
            ]
        );
        assert!(!argv.iter().any(|arg| arg == "--repo"));

        let ghes = GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let ghes_argv = pr_action_argv(&ghes, &action, None).unwrap();
        assert_eq!(
            &ghes_argv[ghes_argv.len() - 2..],
            ["--hostname", "git.corp.example"]
        );

        let stdin_bytes = pr_action_stdin(&action).unwrap().expect("stdin payload");
        let parsed: Value = serde_json::from_slice(&stdin_bytes).unwrap();
        assert_eq!(parsed["event"], "REQUEST_CHANGES");
        assert_eq!(parsed["body"], "");
        assert_eq!(parsed["commit_id"], oid);
        let comments = parsed["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0]["path"], "src/auth.ts");
        assert_eq!(comments[0]["line"], 11);
        assert_eq!(comments[0]["side"], "RIGHT");
        assert!(comments[0].get("start_line").is_none());
        assert_eq!(comments[1]["start_line"], 15);
        assert_eq!(comments[1]["start_side"], "LEFT");
        assert_eq!(comments[1]["line"], 18);
        assert_eq!(comments[1]["side"], "LEFT");
    }

    #[test]
    fn run_pr_action_accepts_scoped_reviews_api_and_rejects_arbitrary_paths() {
        let valid_argv: Vec<String> = [
            "gh",
            "api",
            "--method",
            "POST",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
            "repos/acme/gitpulse/pulls/42/reviews",
            "--input",
            "-",
            "--hostname",
            "git.corp.example",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert!(validate_pr_action_argv(&valid_argv, true).unwrap());
        // run_pr_action accepts the valid argv and proceeds to repo validation.
        let err = run_pr_action("/nonexistent", &valid_argv, Some(b"{}")).unwrap_err();
        assert!(
            !err.contains("Not a pull-request") && !err.contains("Unsupported gh api"),
            "expected repo validation error, got: {err:?}"
        );

        let rejected_cases: &[&[&str]] = &[
            &[
                "gh",
                "api",
                "--method",
                "POST",
                "repos/acme/gitpulse/issues/42/comments",
                "--input",
                "-",
            ],
            &[
                "gh",
                "api",
                "--method",
                "POST",
                "repos/acme/gitpulse/pulls/42/merge",
                "--input",
                "-",
            ],
            &[
                "gh",
                "api",
                "--method",
                "POST",
                "repos/acme/gitpulse/pulls/42/reviews/1/dismissals",
                "--input",
                "-",
            ],
            &[
                "gh",
                "api",
                "--method",
                "DELETE",
                "repos/acme/gitpulse/pulls/42/reviews",
                "--input",
                "-",
            ],
            &[
                "gh",
                "api",
                "--method",
                "POST",
                "repos/acme/gitpulse/pulls/42/reviews?extra=1",
                "--input",
                "-",
            ],
            &["gh", "api", "--method", "POST", "user", "--input", "-"],
        ];
        for case in rejected_cases {
            let argv: Vec<String> = case.iter().map(|s| (*s).to_string()).collect();
            assert!(
                validate_pr_action_argv(&argv, true).is_err(),
                "expected rejection for {case:?}"
            );
            assert!(
                run_pr_action("/nonexistent", &argv, Some(b"{}")).is_err(),
                "expected run_pr_action rejection for {case:?}"
            );
        }
        // Missing stdin is also rejected.
        assert!(validate_pr_action_argv(&valid_argv, false).is_err());
    }

    #[test]
    fn thread_actions_build_raw_field_graphql_argv_the_runner_accepts() {
        let ghes = GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let reply = PrAction::ReplyThread {
            number: 7,
            thread_id: "PRRT_kwDO123".into(),
            body: "@not-a-file".into(),
        };
        let argv = pr_action_argv(&ghes, &reply, None).unwrap();
        assert_eq!(
            argv,
            [
                "gh",
                "api",
                "graphql",
                "-f",
                &format!("query={REPLY_THREAD_MUTATION}"),
                "-f",
                "threadId=PRRT_kwDO123",
                "-f",
                "body=@not-a-file",
                "--hostname",
                "git.corp.example",
            ]
        );
        assert!(!validate_pr_action_argv(&argv, false).unwrap());
        assert!(pr_action_stdin(&reply).unwrap().is_none());

        for (resolved, mutation) in [
            (true, RESOLVE_THREAD_MUTATION),
            (false, UNRESOLVE_THREAD_MUTATION),
        ] {
            let action = PrAction::ResolveThread {
                number: 7,
                thread_id: "PRRT_kwDO123".into(),
                resolved,
            };
            let argv = pr_action_argv(&acme(), &action, None).unwrap();
            assert_eq!(argv.len(), 7);
            assert_eq!(argv[4], format!("query={mutation}"));
            assert_eq!(argv[6], "threadId=PRRT_kwDO123");
            assert!(!validate_pr_action_argv(&argv, false).unwrap());
        }
    }

    #[test]
    fn thread_actions_refuse_bad_ids_and_empty_replies() {
        let reply = |number: u64, thread_id: &str, body: &str| PrAction::ReplyThread {
            number,
            thread_id: thread_id.into(),
            body: body.into(),
        };
        let resolve = |number: u64, thread_id: &str| PrAction::ResolveThread {
            number,
            thread_id: thread_id.into(),
            resolved: true,
        };
        for action in [
            reply(0, "PRRT_1", "hi"),
            reply(7, "", "hi"),
            reply(7, "-evil", "hi"),
            reply(7, "PRRT 1", "hi"),
            reply(7, "PRRT_1", " \n"),
            reply(7, "PRRT_1", "a\u{202E}b"),
            resolve(0, "PRRT_1"),
            resolve(7, "PRRT_1\n"),
        ] {
            assert!(
                pr_action_argv(&acme(), &action, None).is_err(),
                "{action:?}"
            );
        }
    }

    #[test]
    fn a_viewed_mark_renders_one_exact_mutation() {
        let set = |id: &str, path: &str, viewed: bool| PrAction::SetFileViewed {
            number: 7,
            pull_request_id: id.into(),
            path: path.into(),
            viewed,
        };
        for (viewed, mutation) in [
            (true, MARK_FILE_VIEWED_MUTATION),
            (false, UNMARK_FILE_VIEWED_MUTATION),
        ] {
            let action = set("PR_kwDO123", "@src/a b.ts", viewed);
            let argv = pr_action_argv(&acme(), &action, None).unwrap();
            assert_eq!(
                argv,
                [
                    "gh",
                    "api",
                    "graphql",
                    "-f",
                    &format!("query={mutation}"),
                    "-f",
                    "pullRequestId=PR_kwDO123",
                    "-f",
                    "path=@src/a b.ts",
                ]
            );
            assert!(!validate_pr_action_argv(&argv, false).unwrap());
            assert!(validate_pr_action_argv(&argv, true).is_err());
            assert!(pr_action_stdin(&action).unwrap().is_none());
        }
        for refused in [
            set("", "a.ts", true),
            set("-evil", "a.ts", true),
            set("PR_1", "", true),
            set("PR_1", "a\nb", true),
        ] {
            assert!(
                pr_action_argv(&acme(), &refused, None).is_err(),
                "{refused:?}"
            );
        }
        let parsed: PrAction = serde_json::from_str(
            r#"{"kind":"set_file_viewed","number":7,"pull_request_id":"PR_1","path":"a.ts","viewed":true}"#,
        )
        .unwrap();
        assert_eq!(parsed, set("PR_1", "a.ts", true));
    }

    #[test]
    fn viewed_files_query_and_parser_read_states_and_pages() {
        assert!(!pr_viewed_files_graphql_query(7, false).contains("$after"));
        let next = pr_viewed_files_graphql_query(7, true);
        assert!(next.contains("$after: String!"));
        assert!(next.contains("files(first: 100, after: $after)"));

        let mut report = PullRequestViewedFiles {
            number: 7,
            pull_request_id: String::new(),
            files: Vec::new(),
            truncated: false,
        };
        let page = |nodes: Value, more: bool| {
            serde_json::json!({ "data": { "repository": { "pullRequest": {
                "id": "PR_1",
                "files": {
                    "pageInfo": { "hasNextPage": more, "endCursor": "c1" },
                    "nodes": nodes,
                },
            } } } })
            .to_string()
        };
        let first = page(
            serde_json::json!([
                { "path": "a.ts", "viewerViewedState": "VIEWED" },
                { "path": "b.ts", "viewerViewedState": "DISMISSED" },
                null,
            ]),
            true,
        );
        assert_eq!(
            append_pr_viewed_page(&mut report, &first)
                .unwrap()
                .as_deref(),
            Some("c1")
        );
        assert!(report.truncated);
        let last = page(
            serde_json::json!([{ "path": "c.ts", "viewerViewedState": "SOMETHING_NEW" }]),
            false,
        );
        assert_eq!(append_pr_viewed_page(&mut report, &last).unwrap(), None);
        assert!(!report.truncated);
        assert_eq!(report.pull_request_id, "PR_1");
        let states: Vec<(&str, &str)> = report
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.state.as_str()))
            .collect();
        assert_eq!(
            states,
            [
                ("a.ts", "VIEWED"),
                ("b.ts", "DISMISSED"),
                ("c.ts", "UNVIEWED")
            ]
        );

        // No file list is an error, not "nothing viewed yet".
        let unknown = r#"{"data":{"repository":{"pullRequest":{"id":"PR_1","files":null}}}}"#;
        assert!(append_pr_viewed_page(&mut report, unknown).is_err());
        let refused = r#"{"data":null,"errors":[{"message":"API rate limit exceeded"}]}"#;
        assert!(append_pr_viewed_page(&mut report, refused)
            .unwrap_err()
            .contains("rate limit"));
    }

    #[test]
    fn run_pr_action_refuses_any_other_graphql_document() {
        let mark = format!("query={MARK_FILE_VIEWED_MUTATION}");
        let resolve = format!("query={RESOLVE_THREAD_MUTATION}");
        let reply = format!("query={REPLY_THREAD_MUTATION}");
        let cases: &[&[&str]] = &[
            &[
                "-f",
                "query=mutation { deleteRef(input: {}) { clientMutationId } }",
                "-f",
                "threadId=PRRT_1",
            ],
            // `-F` reads files and guesses types.
            &["-F", &resolve, "-f", "threadId=PRRT_1"],
            &["-f", &resolve, "-f", "threadId=-evil"],
            &["-f", &resolve, "-f", "owner=acme"],
            &["-f", &resolve, "-f", "threadId=PRRT_1", "-f", "body=x"],
            &["-f", &reply, "-f", "threadId=PRRT_1"],
            &["-f", &resolve, "-f", "threadId=PRRT_1", "--hostname", "-x"],
            &["-f", &resolve, "-f", "threadId=PRRT_1", "--paginate"],
            &["-f", &mark, "-f", "pullRequestId=PR_1"],
            &["-f", &mark, "-f", "pullRequestId=-x", "-f", "path=a.ts"],
            &["-f", &mark, "-f", "pullRequestId=PR_1", "-F", "path=@a.ts"],
            &[
                "-f",
                &resolve,
                "-f",
                "pullRequestId=PR_1",
                "-f",
                "path=a.ts",
            ],
        ];
        for case in cases {
            let argv: Vec<String> = ["gh", "api", "graphql"]
                .iter()
                .chain(case.iter())
                .map(|s| s.to_string())
                .collect();
            assert!(validate_pr_action_argv(&argv, false).is_err(), "{case:?}");
            assert!(
                run_pr_action("/nonexistent", &argv, None).is_err(),
                "{case:?}"
            );
        }
    }

    #[test]
    fn pr_threads_query_and_parser_read_anchors_state_and_pagination() {
        let first = pr_threads_graphql_query(7, false);
        assert!(first.contains("pullRequest(number: 7)"));
        assert!(!first.contains("$after"));
        let next = pr_threads_graphql_query(7, true);
        assert!(next.contains("$after: String!"));
        assert!(next.contains("reviewThreads(first: 50, after: $after)"));

        let payload = serde_json::json!({
            "data": { "repository": { "pullRequest": { "reviewThreads": {
                "totalCount": 3,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29y" },
                "nodes": [
                    {
                        "id": "PRRT_1",
                        "isResolved": false,
                        "isOutdated": false,
                        "path": "src/auth.ts",
                        "line": 14,
                        "originalLine": 12,
                        "startLine": 13,
                        "diffSide": "RIGHT",
                        "comments": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "id": "PRRC_1",
                                    "author": { "login": "alice" },
                                    "body": "Check\u{202E} this",
                                    "path": "src/auth.ts",
                                    "line": 14,
                                    "originalLine": 12,
                                    "createdAt": "2026-01-02T03:04:05Z",
                                    "url": "https://github.com/acme/gitpulse/pull/7#discussion_r1"
                                },
                                null,
                                { "id": "PRRC_2", "author": null, "body": "from a deleted account" }
                            ]
                        }
                    },
                    null,
                    {
                        "id": "PRRT_2",
                        "isResolved": true,
                        "isOutdated": true,
                        "path": "src/old.ts",
                        "line": null,
                        "originalLine": 9,
                        "startLine": null,
                        "diffSide": "LEFT",
                        "comments": { "pageInfo": { "hasNextPage": true }, "nodes": [] }
                    }
                ]
            } } } }
        });
        let page = parse_pr_threads_page(7, &payload.to_string()).unwrap();
        assert_eq!(page.total_count, 3);
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("Y3Vyc29y"));
        assert_eq!(page.threads.len(), 2);

        let open = &page.threads[0];
        assert_eq!(
            (open.start_line, open.line, open.original_line),
            (Some(13), Some(14), Some(12))
        );
        assert_eq!(open.diff_side, "RIGHT");
        assert!(!open.is_resolved && !open.is_outdated && !open.comments_truncated);
        assert_eq!(open.comments.len(), 2);
        assert_eq!(open.comments[0].author, "alice");
        assert_eq!(open.comments[0].body, "Check this");
        assert_eq!(open.comments[1].author, "");

        let resolved = &page.threads[1];
        assert_eq!((resolved.line, resolved.original_line), (None, Some(9)));
        assert_eq!(resolved.diff_side, "LEFT");
        assert!(resolved.is_resolved && resolved.is_outdated && resolved.comments_truncated);

        let refused = r#"{"data":null,"errors":[{"message":"Resource not accessible"}]}"#;
        assert!(parse_pr_threads_page(7, refused)
            .err()
            .is_some_and(|e| e.contains("Resource not accessible")));
        let missing = r#"{"data":{"repository":{"pullRequest":null}}}"#;
        assert!(parse_pr_threads_page(7, missing)
            .err()
            .is_some_and(|e| e.contains("#7 was not found")));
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
                ..
            }
        ));
        let comment: PrAction =
            serde_json::from_str(r#"{"kind":"comment","number":1880,"body":"Thanks!"}"#).unwrap();
        assert!(matches!(comment, PrAction::Comment { number: 1880, .. }));
        let toggle: PrAction = serde_json::from_str(
            r#"{"kind":"toggle_checklist_item","number":1880,"item_index":2,"expected_checked":false,"expected_body":"- [ ] a","item_label":"a"}"#,
        )
        .unwrap();
        assert!(matches!(
            toggle,
            PrAction::ToggleChecklistItem {
                number: 1880,
                item_index: 2,
                expected_checked: false,
                ..
            }
        ));
        let reply: PrAction = serde_json::from_str(
            r#"{"kind":"reply_thread","number":4,"thread_id":"PRRT_1","body":"Fixed"}"#,
        )
        .unwrap();
        assert!(matches!(reply, PrAction::ReplyThread { number: 4, .. }));
        let resolve: PrAction = serde_json::from_str(
            r#"{"kind":"resolve_thread","number":4,"thread_id":"PRRT_1","resolved":true}"#,
        )
        .unwrap();
        assert!(matches!(
            resolve,
            PrAction::ResolveThread { resolved: true, .. }
        ));
        for (json, expected) in [
            (
                r#"{"kind":"ready","number":4}"#,
                PrAction::Ready {
                    number: 4,
                    undo: false,
                },
            ),
            (
                r#"{"kind":"edit","number":4,"base":"main"}"#,
                PrAction::Edit {
                    number: 4,
                    title: None,
                    body: None,
                    expected_body: None,
                    base: Some("main".into()),
                },
            ),
            (
                r#"{"kind":"close","number":4}"#,
                PrAction::Close { number: 4 },
            ),
            (
                r#"{"kind":"reopen","number":4}"#,
                PrAction::Reopen { number: 4 },
            ),
            (
                r#"{"kind":"update_branch","number":4,"rebase":true}"#,
                PrAction::UpdateBranch {
                    number: 4,
                    rebase: true,
                },
            ),
        ] {
            assert_eq!(serde_json::from_str::<PrAction>(json).unwrap(), expected);
        }
    }

    #[test]
    fn patch_checklist_item_body_toggles_only_the_box_that_was_clicked() {
        let body = concat!(
            "<!-- template\r\n",
            "- [ ] inside a comment\r\n",
            "-->\r\n",
            "## Verification\r\n\r\n",
            "```markdown\r\n",
            "- [ ] inside fence\r\n",
            "```\r\n\r\n",
            "- [ ] First task\r\n",
            "  * [X] Nested checked task\r\n",
            "- [ ] Mentions `[ ]` twice [ ]\r\n",
            "\r\n",
            "1. [ ] Ordered task\r\n",
            "\r\n",
            "> + [ ] Quoted task\r\n",
        );
        for (index, checked, before, after) in [
            (0, false, "- [ ] First task", "- [x] First task"),
            (1, true, "* [X] Nested", "* [ ] Nested"),
            (2, false, "- [ ] Mentions", "- [x] Mentions"),
            (3, false, "1. [ ] Ordered", "1. [x] Ordered"),
            (4, false, "> + [ ] Quoted", "> + [x] Quoted"),
        ] {
            assert_eq!(
                patch_checklist_item_body(body, body, index, checked).unwrap(),
                body.replace(before, after),
                "item {index}"
            );
        }
    }

    /// The description is shown with GitHub's hidden comments and fold tags
    /// taken out. Taking a fold out can turn plain text into a list, so the
    /// boxes on screen are more than the source alone would draw, and a click
    /// must still reach the line it was made on.
    #[test]
    fn a_checklist_click_lands_on_its_line_when_folds_and_comments_are_taken_out() {
        let body = concat!(
            "Fix. <!-- - [ ] not a box -->\r\n\r\n",
            "<details><summary>Steps</summary>\r\n",
            "- [ ] folded, tight\r\n",
            "</details>\r\n\r\n",
            "<details>\r\n<summary>More</summary>\r\n\r\n",
            "- [x] folded, spaced\r\n",
            "  <!-- - [ ] hidden -->\r\n",
            "\r\n</details>\r\n\r\n",
            "- [ ] <sub>last</sub>\r\n",
        );
        let boxes = |html: &str| html.matches("type=\"checkbox\"").count();
        assert_eq!(
            boxes(&crate::markdown::render_github(body).unwrap().html),
            3
        );
        // The case this pins: the source rendered as is has one box fewer.
        assert_eq!(boxes(&crate::markdown::render(body, None).unwrap().html), 2);
        for (index, checked, before, after) in [
            (0, false, "- [ ] folded, tight", "- [x] folded, tight"),
            (1, true, "- [x] folded, spaced", "- [ ] folded, spaced"),
            (2, false, "- [ ] <sub>last", "- [x] <sub>last"),
        ] {
            assert_eq!(
                patch_checklist_item_body(body, body, index, checked).unwrap(),
                body.replace(before, after),
                "item {index}"
            );
        }
    }

    #[test]
    fn patch_checklist_item_body_compares_what_was_shown_and_keeps_the_rest() {
        // The detail view strips hidden characters; the source keeps them.
        let remote = "\u{202E}- [ ] First\n- [ ] Second\n";
        let shown = sanitize_gh_body(remote);
        assert_ne!(shown, remote);
        assert_eq!(
            patch_checklist_item_body(remote, &shown, 1, false).unwrap(),
            "\u{202E}- [ ] First\n- [x] Second\n"
        );
    }

    #[test]
    fn patch_checklist_item_body_refuses_conflicts() {
        let body = "- [ ] First\n- [x] Second\n";
        for (remote, index, checked) in [
            // The description was edited meanwhile.
            ("- [ ] First edited\n- [x] Second\n", 0, false),
            // The box is not in the state that was shown.
            (body, 0, true),
            // There is no such box.
            (body, 5, false),
        ] {
            assert!(
                patch_checklist_item_body(remote, body, index, checked)
                    .unwrap_err()
                    .contains("Conflict"),
                "{remote:?} {index} {checked}"
            );
        }
    }

    #[test]
    fn pr_timeline_graphql_query_and_parser_handle_comments_reviews_and_pagination() {
        assert!(pr_timeline_graphql_query(0, None, None).is_err());
        assert!(pr_timeline_graphql_query(1880, None, Some("bad\ncursor")).is_err());
        let q = pr_timeline_graphql_query(1880, Some(100), Some("cursor\"1")).unwrap();
        assert!(q.contains("pullRequest(number: 1880)"));
        assert!(q.contains("first: 50"));
        assert!(q.contains(r#"after: "cursor\"1""#));
        // Each field is its own token; run together, GitHub rejects the query.
        let tokens: Vec<&str> = q.split_whitespace().collect();
        for field in [
            "totalCount",
            "__typename",
            "submittedAt",
            "originalLine",
            "path",
        ] {
            assert!(tokens.contains(&field), "{field} in {q}");
        }

        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "timelineItems": {
                            "totalCount": 3,
                            "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjI=" },
                            "nodes": [
                                {
                                    "__typename": "IssueComment",
                                    "id": "IC_1",
                                    "author": { "login": "ada" },
                                    "body": "Looks promising!\u{202E}",
                                    "createdAt": "2026-12-14T10:00:00Z",
                                    "url": "https://github.com/acme/gitpulse/pull/1880#issuecomment-1"
                                },
                                null,
                                {
                                    "__typename": "PullRequestReview",
                                    "id": "PRR_1",
                                    "author": { "login": "grace" },
                                    "body": "Two small notes",
                                    "state": "CHANGES_REQUESTED",
                                    "submittedAt": "2026-12-14T11:00:00Z",
                                    "createdAt": "2026-12-14T10:55:00Z",
                                    "url": "https://github.com/acme/gitpulse/pull/1880#pullrequestreview-1",
                                    "comments": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [
                                            {
                                                "id": "PRRC_1",
                                                "author": { "login": "grace" },
                                                "body": "Guard against empty cursor",
                                                "path": "src-tauri/src/github/mod.rs",
                                                "line": null,
                                                "originalLine": 42,
                                                "createdAt": "2026-12-14T10:58:00Z",
                                                "url": "https://github.com/acme/gitpulse/pull/1880#discussion_r1"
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
        let page = parse_pr_timeline_response(1880, &payload.to_string()).unwrap();
        assert_eq!(page.number, 1880);
        assert_eq!(page.total_count, 3);
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("Y3Vyc29yOjI="));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].kind, "issue_comment");
        assert_eq!(page.items[0].author, "ada");
        assert_eq!(page.items[0].body, "Looks promising!");
        assert_eq!(page.items[1].kind, "review");
        assert_eq!(page.items[1].state, "CHANGES_REQUESTED");
        assert_eq!(page.items[1].review_comments.len(), 1);
        assert_eq!(
            page.items[1].review_comments[0].path,
            "src-tauri/src/github/mod.rs"
        );
        assert_eq!(page.items[1].review_comments[0].line, Some(42));

        let err_payload = serde_json::json!({
            "errors": [{ "message": "Could not resolve to a PullRequest" }]
        });
        assert!(parse_pr_timeline_response(1880, &err_payload.to_string())
            .unwrap_err()
            .contains("Could not resolve"));
    }

    /// A `timelineItems` answer holding `nodes`.
    fn timeline_answer(nodes: serde_json::Value) -> String {
        let total = nodes.as_array().map_or(0, Vec::len);
        serde_json::json!({ "data": { "repository": { "pullRequest": { "timelineItems": {
            "totalCount": total,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": nodes
        } } } } })
        .to_string()
    }

    #[test]
    fn the_timeline_and_thread_queries_only_read() {
        let queries = [
            pr_timeline_graphql_query(4242, None, None).unwrap(),
            pr_threads_graphql_query(4242, true),
        ];
        for query in queries {
            assert!(query.starts_with("query("), "{query}");
            assert!(!query.contains("mutation"), "{query}");
            assert!(query.contains("pullRequest(number: 4242)"), "{query}");
            assert_eq!(query.matches('{').count(), query.matches('}').count());
            assert_eq!(query.matches('(').count(), query.matches(')').count());
        }
    }

    #[test]
    fn a_pull_request_nobody_wrote_on_reads_as_empty() {
        let page = parse_pr_timeline_response(7, &timeline_answer(serde_json::json!([]))).unwrap();
        assert!(page.items.is_empty() && !page.has_next_page);
        assert_eq!(page.total_count, 0);
        let none = serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "totalCount": 0,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": []
        } } } } });
        let threads = parse_pr_threads_page(7, &none.to_string()).unwrap();
        assert!(threads.threads.is_empty() && !threads.has_next_page);
    }

    #[test]
    fn an_answer_without_a_pull_request_is_an_error_not_an_empty_one() {
        for answer in [
            "",
            "[]",
            r#"{"message":"Bad credentials"}"#,
            r#"{"data":{"repository":null}}"#,
        ] {
            assert!(parse_pr_timeline_response(7, answer).is_err(), "{answer}");
            assert!(parse_pr_threads_page(7, answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_long_comment_keeps_its_beginning_on_a_character_boundary() {
        let body = format!("First line\n{}", "é".repeat(PR_BODY_DISPLAY_BYTES));
        let answer = timeline_answer(serde_json::json!([
            { "__typename": "IssueComment", "id": "1", "body": body }
        ]));
        let page = parse_pr_timeline_response(7, &answer).unwrap();
        let item = &page.items[0];
        assert!(item.body_truncated && item.body.len() <= PR_BODY_DISPLAY_BYTES);
        assert!(item.body.starts_with("First line\né"));
    }

    #[test]
    fn comment_text_is_cleaned_and_keeps_what_shapes_it() {
        let answer = timeline_answer(serde_json::json!([{
            "__typename": "IssueComment", "id": "1",
            "body": "a\u{202E}b\u{1b}[31m\u{200B} \u{1F468}\u{200D}\u{1F469}\n\tkept"
        }]));
        let page = parse_pr_timeline_response(7, &answer).unwrap();
        assert_eq!(
            page.items[0].body,
            "ab[31m \u{1F468}\u{200D}\u{1F469}\n\tkept"
        );
    }

    #[test]
    fn a_review_not_yet_submitted_is_dated_when_it_was_written() {
        let answer = timeline_answer(serde_json::json!([{
            "__typename": "PullRequestReview", "id": "1", "state": "PENDING",
            "submittedAt": null, "createdAt": "2026-01-01T00:00:00Z"
        }]));
        let page = parse_pr_timeline_response(7, &answer).unwrap();
        assert_eq!(page.items[0].created_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn a_thread_whose_comments_did_not_come_is_still_listed() {
        let answer = serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "totalCount": 1,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [{ "id": "T1", "path": "a.rs", "comments": null }]
        } } } } });
        let page = parse_pr_threads_page(7, &answer.to_string()).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert!(page.threads[0].comments.is_empty());
    }

    #[test]
    fn a_thread_read_says_which_head_it_saw_and_counts_what_github_withheld() {
        assert!(pr_threads_graphql_query(7, false).contains("headRefOid"));
        let answer = |nodes: serde_json::Value| {
            serde_json::json!({ "data": { "repository": { "pullRequest": {
                "headRefOid": "abc1234",
                "reviewThreads": {
                    "totalCount": 2,
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": nodes
                }
            } } } })
            .to_string()
        };
        let one = answer(serde_json::json!([{ "id": "T1", "path": "a.rs" }, null]));
        let report = read_thread_pages(7, |_| Ok(one.clone())).unwrap();
        assert_eq!(report.head_oid, "abc1234");
        assert_eq!((report.threads.len(), report.total_count), (1, 2));
        assert!(report.truncated);

        let both = answer(serde_json::json!([
            { "id": "T1", "path": "a.rs" },
            { "id": "T2", "path": "b.rs" }
        ]));
        assert!(
            !read_thread_pages(7, |_| Ok(both.clone()))
                .unwrap()
                .truncated
        );
    }

    #[test]
    fn a_read_that_cannot_start_says_why() {
        let zero = |e: CommandError| e.contains("Invalid pull request number");
        assert!(fetch_pull_request_threads("/nonexistent/waylode", 0)
            .err()
            .is_some_and(zero));
        assert!(
            fetch_pull_request_timeline("/nonexistent/waylode", 0, None, None)
                .err()
                .is_some_and(zero)
        );
        assert!(fetch_pull_request_threads("/nonexistent/waylode", 7).is_err());
        assert!(fetch_pull_request_timeline("/nonexistent/waylode", 7, None, None).is_err());
    }

    #[test]
    fn a_timeline_comment_says_who_wrote_it_whether_it_changed_and_why_it_is_hidden() {
        let q = pr_timeline_graphql_query(7, None, None).unwrap();
        let tokens: Vec<&str> = q.split_whitespace().collect();
        for field in [
            "authorAssociation",
            "lastEditedAt",
            "isMinimized",
            "minimizedReason",
        ] {
            assert!(tokens.contains(&field), "{field} in {q}");
        }
        let payload = serde_json::json!({ "data": { "repository": { "pullRequest": { "timelineItems": {
            "totalCount": 3,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [
                { "__typename": "IssueComment", "id": "1", "body": "a", "authorAssociation": "MEMBER",
                  "lastEditedAt": "2026-12-14T10:00:00Z", "isMinimized": true, "minimizedReason": "SPAM" },
                { "__typename": "IssueComment", "id": "2", "body": "b", "isMinimized": true, "minimizedReason": null },
                // A reason without the flag: GitHub shows this one.
                { "__typename": "IssueComment", "id": "3", "body": "c", "lastEditedAt": null,
                  "isMinimized": false, "minimizedReason": "RESOLVED" },
            ]
        } } } } });
        let page = parse_pr_timeline_response(7, &payload.to_string()).unwrap();
        let said: Vec<_> = page
            .items
            .iter()
            .map(|i| {
                (
                    i.author_association.as_str(),
                    i.edited,
                    i.minimized_reason.as_str(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                ("MEMBER", true, "spam"),
                ("", false, "hidden"),
                ("", false, "")
            ]
        );
    }

    #[test]
    fn a_section_github_refused_is_an_error_not_an_empty_answer() {
        for section in ["timelineItems", "reviewThreads"] {
            let read = |stdout: &str| match section {
                "timelineItems" => parse_pr_timeline_response(7, stdout).err(),
                _ => parse_pr_threads_page(7, stdout).err(),
            };
            let mut answer = serde_json::json!({
                "data": { "repository": { "pullRequest": { section: null } } }
            });
            assert!(
                read(&answer.to_string()).is_some_and(|e| e.contains(section)),
                "{section}: null"
            );
            // GitHub sends its reason beside whatever part it did answer.
            answer["errors"] = serde_json::json!([{ "message": "Resource not accessible" }]);
            assert!(
                read(&answer.to_string()).is_some_and(|e| e.contains("Resource not accessible")),
                "{section}: partial data"
            );
        }
    }

    #[test]
    fn a_deleted_account_leaves_the_author_of_a_timeline_entry_empty() {
        let payload = serde_json::json!({ "data": { "repository": { "pullRequest": { "timelineItems": {
            "totalCount": 1,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [{ "__typename": "IssueComment", "id": "1", "author": null, "body": "a" }]
        } } } } });
        let page = parse_pr_timeline_response(7, &payload.to_string()).unwrap();
        assert_eq!(page.items[0].author, "");
    }

    #[test]
    fn a_thread_on_a_whole_file_has_no_line() {
        assert!(pr_threads_graphql_query(7, false).contains("subjectType"));
        // GitHub gives a file thread a line of 1 that nobody chose.
        let payload = serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "totalCount": 2,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [
                { "id": "T1", "path": "a.rs", "subjectType": "FILE", "line": 1, "originalLine": 1, "startLine": 1,
                  "comments": { "nodes": [] } },
                { "id": "T2", "path": "a.rs", "subjectType": "LINE", "line": null, "originalLine": 1,
                  "comments": { "nodes": [] } },
            ]
        } } } } });
        let threads = parse_pr_threads_page(7, &payload.to_string())
            .unwrap()
            .threads;
        let lines = |t: &PullRequestReviewThread| (t.line, t.original_line, t.start_line);
        assert_eq!(lines(&threads[0]), (None, None, None));
        assert_eq!(lines(&threads[1]), (None, Some(1), None));
    }

    #[test]
    fn a_review_thread_carries_the_end_of_the_code_it_was_written_on() {
        let q = pr_threads_graphql_query(7, false);
        assert!(q.contains("opening: comments(first: 1) { nodes { diffHunk } }"));
        assert!(q.contains("resolvedBy { login }"));
        let long = format!(
            "@@ -1 +1 @@\n{}\n+last\u{202E}",
            "+é\n".repeat(MAX_HUNK_BYTES)
        );
        let payload = serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "totalCount": 2,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [
                { "id": "T1", "path": "a.rs", "isResolved": true, "resolvedBy": { "login": "ada" },
                  "opening": { "nodes": [{ "diffHunk": long }] }, "comments": { "nodes": [] } },
                { "id": "T2", "path": "a.rs", "resolvedBy": null, "opening": null, "comments": { "nodes": [] } },
            ]
        } } } } });
        let threads = parse_pr_threads_page(7, &payload.to_string())
            .unwrap()
            .threads;
        assert_eq!(threads[0].resolved_by, "ada");
        let hunk = &threads[0].diff_hunk;
        assert!(
            hunk.len() <= MAX_HUNK_BYTES && hunk.starts_with("+é\n") && hunk.ends_with("+last")
        );
        assert_eq!(
            (
                threads[1].resolved_by.as_str(),
                threads[1].diff_hunk.as_str()
            ),
            ("", "")
        );
    }

    #[test]
    fn parse_pr_view_reads_detail_and_caps_the_body_on_a_char_boundary() {
        let body = format!("{}é", "x".repeat(PR_BODY_DISPLAY_BYTES - 1));
        let json = serde_json::json!({
            "number": 5, "title": "T", "state": "OPEN", "url": "https://github.com/acme/gitpulse/pull/5",
            "isDraft": false, "author": {"login": "ada"}, "headRefName": "feat", "baseRefName": "main",
            "headRefOid": "b".repeat(40), "body": body, "additions": 3, "deletions": 1, "changedFiles": 2,
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null,
            "statusCheckRollup": [{"conclusion": "SUCCESS", "status": "COMPLETED"}],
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
        assert!(!detail.is_cross_repository);
        assert_eq!(detail.head_owner, "");
        assert!(parse_pr_view(b"not json").is_err());
        let hidden = format!("Shown.\n\n<!-- state {} -->", "x".repeat(200));
        assert_eq!(markdown_cut(hidden, 100), ("Shown.".into(), true));
        let code = format!("```\n<!-- kept {}", "x".repeat(200));
        assert_eq!(markdown_cut(code.clone(), 100), (code[..100].into(), true));
    }

    /// A fork's `main` must not read as this repository's `main`.
    #[test]
    fn parse_pr_view_says_whose_branch_a_fork_offers() {
        for (owner, expected) in [
            (
                serde_json::json!({ "id": "X", "login": "contrib" }),
                "contrib",
            ),
            // The fork was deleted.
            (Value::Null, ""),
        ] {
            let json = serde_json::json!({
                "number": 6, "title": "T", "state": "OPEN", "url": "https://github.com/acme/gitpulse/pull/6",
                "headRefName": "main", "baseRefName": "main",
                "isCrossRepository": true, "headRepositoryOwner": owner,
            });
            let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
            assert!(detail.is_cross_repository);
            assert_eq!(detail.head_owner, expected);
        }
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
    /// `load_github_context` spawns five concurrent `gh` calls against `cmd.exe`.
    fn install_fake_gh(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let log_dir = dir.join("argv-logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let unix_log = log_dir.join("unix.log");
        let unix_sh = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> {log}\n\
             case \"$1\" in --version) echo 'gh version 2.102.0'; exit 0;; esac\n\
             if [ \"$1\" = api ] && [ \"$2\" = graphql ]; then\n\
               echo '{{\"data\":{{\"repository\":{{\"pullRequests\":{{\"totalCount\":0,\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}}}}}}}}'\n\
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
             if \"!FIRST!\"==\"api\" if \"!SECOND!\"==\"graphql\" (\r\n\
               echo {{\"data\":{{\"repository\":{{\"pullRequests\":{{\"totalCount\":0,\"pageInfo\":{{\"hasNextPage\":false,\"endCursor\":null}},\"nodes\":[]}}}}}}}}\r\n\
               exit /b 0\r\n\
             )\r\n\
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
    /// `--hostname` flag, so one in the argv fails the whole panel. The
    /// signed-in login comes from `gh api`, which takes only `--hostname`.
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
        for sub in ["issue list", "run list", "release list", "pr checkout"] {
            assert!(
                calls
                    .lines()
                    .any(|l| l.starts_with(sub) && l.contains("--repo acme.ghe.com/o/r")),
                "`gh {sub}` was not pinned with --repo acme.ghe.com/o/r:\n{calls}"
            );
            assert!(
                !calls
                    .lines()
                    .any(|l| l.starts_with(sub) && l.contains("--hostname")),
                "`gh {sub}` must never pass --hostname:\n{calls}"
            );
        }
        assert!(
            calls
                .lines()
                .any(|l| l.starts_with("api graphql") && l.contains("--hostname acme.ghe.com")),
            "`gh api graphql` was not pinned with --hostname acme.ghe.com:\n{calls}"
        );
        // `gh api` is the other way round: it has no `--repo`, and without
        // `--hostname` it would name the reader's github.com account.
        let (api, repo_calls): (Vec<&str>, Vec<&str>) =
            calls.lines().partition(|l| l.starts_with("api "));
        assert!(
            repo_calls.iter().all(|l| !l.contains("--hostname")),
            "{calls}"
        );
        assert!(
            api.iter()
                .any(|l| l.starts_with("api user") && l.contains("--hostname acme.ghe.com")),
            "{calls}"
        );
    }

    #[test]
    fn graphql_pr_page_parses_cursor_total_count_reviews_and_rollup() {
        let payload = br#"{
            "data": {
                "repository": {
                    "pullRequests": {
                        "totalCount": 81,
                        "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjUw" },
                        "nodes": [
                            {
                                "number": 74,
                                "title": "Add worktree cleanup guard",
                                "state": "OPEN",
                                "headRefName": "fix/worktree-cleanup",
                                "headRefOid": "0123456789abcdef0123456789abcdef01234567",
                                "baseRefName": "main",
                                "url": "https://github.com/bharathvbcr/GitPulse/pull/74",
                                "isDraft": false,
                                "createdAt": "2026-12-09T10:00:00Z",
                                "updatedAt": "2026-12-10T10:00:00Z",
                                "reviewDecision": "APPROVED",
                                "isCrossRepository": false,
                                "headRepositoryOwner": { "login": "bharathvbcr" },
                                "author": { "login": "bharathvbcr" },
                                "additions": 12, "deletions": 3, "changedFiles": 2,
                                "assignees": { "nodes": [{ "login": "ada" }, null, { "login": "" }] },
                                "reviews": {
                                    "nodes": [
                                        { "submittedAt": "2026-12-09T11:00:00Z", "state": "COMMENTED", "author": { "login": "bharathvbcr" } },
                                        { "submittedAt": "2026-12-09T12:00:00Z", "state": "COMMENTED" },
                                        { "submittedAt": "2026-12-09T14:00:00Z", "state": "APPROVED" }
                                    ]
                                },
                                "commits": {
                                    "nodes": [{
                                        "commit": {
                                            "statusCheckRollup": {
                                                "state": "SUCCESS",
                                                "contexts": {
                                                    "nodes": [
                                                        { "__typename": "CheckRun", "conclusion": "SUCCESS", "status": "COMPLETED" }
                                                    ]
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        ]
                    }
                }
            }
        }"#;
        let page = parse_pr_graphql_page(payload, PrState::Open).unwrap();
        assert_eq!(page.total_count, Some(81));
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("Y3Vyc29yOjUw"));
        assert_eq!(page.state, PrState::Open);
        assert_eq!(page.pull_requests.len(), 1);
        let pr = &page.pull_requests[0];
        assert_eq!(pr.number, 74);
        assert_eq!(pr.ci_status, "success");
        // The author's own entry came first and is not a review.
        assert_eq!(pr.first_review_at, "2026-12-09T12:00:00Z");
        assert_eq!(pr.author, "bharathvbcr");
        assert_eq!(pr.assignees, ["ada"]);
        assert_eq!(
            (pr.additions, pr.deletions, pr.changed_files),
            (Some(12), Some(3), Some(2))
        );
        assert_eq!(pr.head_owner, "bharathvbcr");
        assert_eq!(pr.head_oid, "0123456789abcdef0123456789abcdef01234567");
    }

    /// A row of the paged listing carries the same facts as one of `gh pr list`,
    /// and the author's own replies are not a review of it.
    #[test]
    fn a_graphql_row_carries_its_author_and_size_and_skips_the_authors_own_reviews() {
        let payload = serde_json::json!({ "data": { "repository": { "pullRequests": {
            "totalCount": 1, "pageInfo": { "hasNextPage": false },
            "nodes": [{
                "number": 7, "title": "T", "state": "OPEN", "headRefName": "a", "baseRefName": "main", "url": "u",
                "author": { "login": "ada" }, "additions": 12, "deletions": 0, "changedFiles": 3,
                "reviews": { "nodes": [
                    { "submittedAt": "2026-12-09T10:00:00Z", "state": "COMMENTED", "author": { "login": "Ada" } },
                    { "submittedAt": "2026-12-09T12:00:00Z", "state": "APPROVED", "author": { "login": "bea" } }
                ] }
            }]
        } } } });
        let page = parse_pr_graphql_page(payload.to_string().as_bytes(), PrState::Open).unwrap();
        let pr = &page.pull_requests[0];
        assert_eq!(pr.author, "ada");
        assert_eq!(
            (pr.additions, pr.deletions, pr.changed_files),
            (Some(12), Some(0), Some(3))
        );
        assert_eq!(pr.first_review_at, "2026-12-09T12:00:00Z");
        let query = pr_list_graphql_query(PrState::Open, 50, false);
        for field in ["author { login }", "additions", "deletions", "changedFiles"] {
            assert!(query.contains(field), "{field} in {query}");
        }
    }

    #[test]
    fn graphql_pr_page_reports_the_api_error_instead_of_an_empty_page() {
        let error = parse_pr_graphql_page(
            br#"{"data":{"repository":null},"errors":[{"message":"Could not resolve to a Repository"}]}"#,
            PrState::Open,
        )
        .unwrap_err();
        assert!(error.contains("Could not resolve"), "{error}");
        assert!(parse_pr_graphql_page(br#"{"data":null}"#, PrState::Open).is_err());
    }

    /// The panel's rows come from GraphQL and the MCP listing's from `gh pr list`;
    /// the same checks must read the same through both.
    #[test]
    fn graphql_rollup_agrees_with_the_gh_listing() {
        let rollup = |value: Value| {
            let commits = serde_json::json!({
                "nodes": [{ "commit": { "statusCheckRollup": value } }]
            });
            summarize_graphql_rollup(&serde_json::from_value(commits).unwrap())
        };
        let run = |conclusion: Value, status: &str| {
            serde_json::json!({
                "__typename": "CheckRun", "conclusion": conclusion, "status": status
            })
        };
        for checks in [
            vec![run("SUCCESS".into(), "COMPLETED")],
            vec![run("TIMED_OUT".into(), "COMPLETED")],
            vec![run("STALE".into(), "COMPLETED")],
            vec![
                run("SUCCESS".into(), "COMPLETED"),
                run(Value::Null, "IN_PROGRESS"),
            ],
            vec![serde_json::json!({ "__typename": "StatusContext", "state": "PENDING" })],
            vec![run("NOT_A_STATE".into(), "COMPLETED")],
        ] {
            let listed = summarize_checks(&Some(Value::Array(checks.clone())));
            let paged = rollup(serde_json::json!({
                "state": "SUCCESS",
                "contexts": { "pageInfo": { "hasNextPage": false }, "nodes": checks.clone() }
            }));
            let counts = summarize_check_counts(&Some(Value::Array(checks)));
            assert_eq!(paged, (listed, counts));
        }

        // No checks at all, and no head commit to ask about.
        assert_eq!(rollup(Value::Null).0, "none");
        assert_eq!(summarize_graphql_rollup(&None).0, summarize_checks(&None));

        // A failure past the first hundred checks is still a failure.
        assert_eq!(
            rollup(serde_json::json!({
                "state": "FAILURE",
                "contexts": {
                    "pageInfo": { "hasNextPage": true },
                    "nodes": [run("SUCCESS".into(), "COMPLETED")]
                }
            }))
            .0,
            "failure"
        );
    }

    /// A page that was cut keeps its own counts, marked as partial, beside a
    /// status that knows what is past the page.
    #[test]
    fn a_cut_page_of_checks_is_marked_and_keeps_the_rollup_state() {
        for (state, status) in [("FAILURE", "failure"), ("PENDING", "pending")] {
            let checks: Vec<Value> = (0..100)
                .map(|_| serde_json::json!({ "conclusion": "SUCCESS", "status": "COMPLETED" }))
                .collect();
            let row = |cut: bool| {
                let payload = serde_json::json!({ "data": { "repository": { "pullRequests": {
                    "totalCount": 1, "pageInfo": { "hasNextPage": false },
                    "nodes": [{
                        "number": 7, "title": "T", "state": "OPEN", "headRefName": "a",
                        "baseRefName": "main", "url": "u",
                        "commits": { "nodes": [{ "commit": { "statusCheckRollup": {
                            "state": state,
                            "contexts": { "pageInfo": { "hasNextPage": cut }, "nodes": checks }
                        } } }] }
                    }]
                } } } });
                parse_pr_graphql_page(payload.to_string().as_bytes(), PrState::Open)
                    .unwrap()
                    .pull_requests
                    .remove(0)
            };
            let cut = row(true);
            assert_eq!(cut.ci_status, status);
            assert_eq!((cut.checks_passed, cut.checks_total), (100, 100));
            assert!(cut.checks_truncated);
            assert!(!row(false).checks_truncated);
        }
    }

    /// `gh pr list` stops at a hundred checks without saying so.
    #[test]
    fn a_full_page_of_checks_from_gh_is_not_reported_as_a_pass() {
        let row = |passing: usize, last: Option<&str>| {
            let check = |conclusion: &str| serde_json::json!({ "conclusion": conclusion, "status": "COMPLETED" });
            let mut checks: Vec<Value> = (0..passing).map(|_| check("SUCCESS")).collect();
            checks.extend(last.map(check));
            let payload = serde_json::json!([{
                "number": 7, "title": "T", "state": "OPEN", "headRefName": "a",
                "baseRefName": "main", "url": "u", "statusCheckRollup": checks
            }]);
            let (mut prs, _) = parse_pr_list(payload.to_string().as_bytes(), 50).unwrap();
            let pr = prs.remove(0);
            (pr.ci_status, pr.checks_total, pr.checks_truncated)
        };
        assert_eq!(row(100, None), ("unknown".into(), 100, true));
        assert_eq!(row(99, None), ("success".into(), 99, false));
        assert_eq!(row(99, Some("FAILURE")), ("failure".into(), 100, true));
    }

    #[test]
    fn a_pull_request_search_is_one_bounded_argument() {
        let search = "crash --repo other/repo author:alice";
        let args = pr_list_leading_args("merged", Some(search), "51");
        assert_eq!(
            args[..7],
            ["pr", "list", "--state", "merged", "--limit", "51", "--json"]
        );
        assert_eq!(args[8..], ["--search", search]);
        // The plain listing sends no search at all.
        assert_eq!(pr_list_leading_args("open", None, "51").len(), 8);
        for (state, word) in [
            (PrState::Open, "open"),
            (PrState::Closed, "closed"),
            (PrState::Merged, "merged"),
        ] {
            assert_eq!(state.gh_state(), word);
        }
    }

    #[test]
    fn a_pull_request_search_is_judged_before_gh_runs() {
        assert_eq!(
            validate_pr_search("  author:@me label:\"good first issue\" ").unwrap(),
            "author:@me label:\"good first issue\""
        );
        let longest = "é".repeat(MAX_PR_SEARCH_CHARS);
        assert!(validate_pr_search(&longest).is_ok());
        assert!(validate_pr_search(&format!("{longest}x")).is_err());
        for bad in ["", "   ", "a\nb", "a\0b", "a\u{202E}b"] {
            assert!(validate_pr_search(bad).is_err());
            assert!(search_pull_requests("/nope", PrState::Open, bad).is_err());
        }
        // Another repository's pull request would be acted on by number in this one.
        for scoped in [
            "repo:other/app crash",
            "crash REPO:\"other/app\"",
            "(org:other OR user:ada) crash",
            "crash owner:other",
            "(owner:other) crash",
        ] {
            let refusal = validate_pr_search(scoped).unwrap_err();
            assert!(refusal.contains("this repository only"), "{scoped}");
        }
        for fine in [
            "-repo:other/app x",
            "-owner:other x",
            "code owner: missing",
            "user-review-requested:@me",
            "fix user: login",
        ] {
            assert_eq!(validate_pr_search(fine), Ok(fine));
        }
    }

    #[test]
    fn graphql_pr_page_bounds_page_size_and_validates_cursor() {
        assert_eq!(bounded_pr_page_size(None), 50);
        assert_eq!(bounded_pr_page_size(Some(0)), 1);
        assert_eq!(bounded_pr_page_size(Some(25)), 25);
        assert_eq!(bounded_pr_page_size(Some(500)), 50);

        assert_eq!(sanitize_pr_cursor(None).unwrap(), None);
        assert_eq!(sanitize_pr_cursor(Some("   ")).unwrap(), None);
        assert_eq!(sanitize_pr_cursor(Some("abc123")).unwrap(), Some("abc123"));
        assert!(sanitize_pr_cursor(Some("bad\ncursor")).is_err());

        let q_open = pr_list_graphql_query(PrState::Open, 50, false);
        assert!(q_open.contains("states: [OPEN]"));
        assert!(q_open.contains("first: 50"));
        assert!(!q_open.contains("$after"));

        let q_merged = pr_list_graphql_query(PrState::Merged, 200, true);
        assert!(q_merged.contains("states: [MERGED]"));
        assert!(q_merged.contains("first: 50"));
        assert!(q_merged.contains("$after: String!"));
        assert!(q_merged.contains("after: $after"));

        let args =
            gh_graphql_args_with_vars(&assembly_remote(), &q_merged, &[("after", "Y3Vyc29yOjUw")]);
        assert!(args.iter().any(|a| a == "after=Y3Vyc29yOjUw"));
        assert!(!args.iter().any(|a| a == "-F"));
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
        // Written with no process being created meanwhile: a child another test
        // thread forks keeps the file open for writing until its exec, and
        // starting it then fails with "Text file busy".
        crate::procguard::with_inheritance_lock(|| {
            std::fs::write(bin.join("gh"), script)?;
            std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755))
        })
        .unwrap();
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
    /// two rounds. Here a tier answers only once a second one has been asked for,
    /// so a sequential fetch gets no answer for its first tier. The time it all
    /// takes says nothing: on a busy machine two rounds can outlast four.
    #[cfg(unix)]
    #[test]
    fn severity_tiers_are_fetched_concurrently_not_one_after_another() {
        let serial = crate::harness::sidecar::test_serial();
        let asked = tempfile::tempdir().unwrap();
        let (_fixture, path) = fake_alert_gh(&format!(
            "  *severity=*) : > '{0}'/$$; n=0; set -- '{0}'/*
    while [ $# -lt 2 ]; do n=$((n+1)); [ $n -gt 100 ] && exit 1; sleep 0.2; set -- '{0}'/*; done
    printf '[]';;",
            asked.path().display()
        ));
        let _env = crate::test_support::env::bind_env(&serial).set("PATH", path);
        let repo = github_remote_repo();

        let report = load_dependabot_alerts(repo.path().to_str().unwrap());
        assert!(report.available, "{:?}", report.error);
        assert!(
            report.partial_tiers.is_empty(),
            "asked for alone: {:?}",
            report.partial_tiers
        );
        assert_eq!(std::fs::read_dir(asked.path()).unwrap().count(), 4);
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
    use super::tests::acme;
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
    fn issue_texts_are_read_in_one_query_and_a_missing_issue_stays_missing() {
        let query = issue_texts_graphql_query(&[7, 12]);
        assert!(query.contains("i7: issue(number: 7) { number body }"));
        assert!(query.contains("i12: issue(number: 12) { number body }"));
        assert_eq!(query.matches('{').count(), query.matches('}').count());

        let long = "é".repeat(PR_BODY_DISPLAY_BYTES);
        let payload = serde_json::json!({
            "data": { "repository": {
                "i7": { "number": 7, "body": format!("Steps\u{202E}\n1. open\n\n{}", outbox_marker("k-1")) },
                "i8": { "number": 8, "body": "" },
                "i9": { "number": 9, "body": long },
                "i12": null,
            }},
            "errors": [{ "message": "Could not resolve to an Issue with the number of 12." }],
        });
        let texts = parse_issue_texts(&[7, 8, 9, 12], &payload.to_string()).expect("parses");
        let numbers: Vec<u64> = texts.iter().map(|t| t.number).collect();
        // 12 could not be read, which is not the same as 8's empty body.
        assert_eq!(numbers, vec![7, 8, 9]);
        assert_eq!(texts[0].body, "Steps\n1. open");
        assert_eq!(texts[1].body, "");
        assert!(texts[2].body_truncated);
        assert!(texts[2].body.len() <= PR_BODY_DISPLAY_BYTES);
        assert!(!texts[0].body_truncated && !texts[1].body_truncated);
    }

    #[test]
    fn issue_texts_report_githubs_reason_and_refuse_bad_requests() {
        let denied = r#"{"data":{"repository":null},"errors":[{"message":"Could not resolve to a Repository"}]}"#;
        assert!(parse_issue_texts(&[1], denied)
            .unwrap_err()
            .contains("Could not resolve to a Repository"));
        assert!(parse_issue_texts(&[1], "<html>").is_err());
        // Judged before any repository or `gh` is looked at.
        assert_eq!(read_issue_texts("/nope", &[]).unwrap(), Vec::new());
        assert!(read_issue_texts("/nope", &[3, 0]).is_err());
        let many: Vec<u64> = (1..=(MAX_ISSUE_TEXTS as u64 + 1)).collect();
        assert!(read_issue_texts("/nope", &many)
            .unwrap_err()
            .message()
            .contains("At most 50"));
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
    fn pr_files_page_parses_entries_and_stops_at_githubs_last_page() {
        let remote = GitHubRepoRef {
            host: "git.acme.internal".into(),
            owner: "platform".into(),
            name: "core".into(),
        };
        assert_eq!(
            pr_files_endpoint(&remote, 128, 2),
            "repos/platform/core/pulls/128/files?per_page=100&page=2"
        );

        let raw = serde_json::to_vec(&serde_json::json!([
            {
                "sha": "abc", "filename": "src/a.rs", "status": "modified",
                "additions": 1, "deletions": 0, "changes": 1,
                "patch": "@@ -1 +1,2 @@\n fn main() {}\n+let x = 1;"
            },
            {
                "sha": "def", "filename": "src/new.rs", "previous_filename": "src/old.rs",
                "status": "renamed", "additions": 3200, "deletions": 0, "changes": 3200
            }
        ]))
        .unwrap();
        let page = parse_pr_files_page(128, 1, &raw).unwrap();
        assert_eq!((page.number, page.page, page.has_more), (128, 1, false));
        assert!(page.files[0].patch.is_some());
        assert_eq!(page.files[0].previous_filename, None);
        assert_eq!(page.files[1].patch, None);
        assert_eq!(
            page.files[1].previous_filename.as_deref(),
            Some("src/old.rs")
        );

        let full = serde_json::to_vec(
            &(0..PR_FILES_PER_PAGE)
                .map(|i| {
                    serde_json::json!({
                        "filename": format!("f{i}"), "status": "added",
                        "additions": 1, "deletions": 0
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(parse_pr_files_page(128, 1, &full).unwrap().has_more);
        assert!(
            !parse_pr_files_page(128, MAX_PR_FILES_PAGE, &full)
                .unwrap()
                .has_more
        );
        assert!(parse_pr_files_page(128, 1, br#"{"message":"Not Found"}"#).is_err());
    }

    #[test]
    fn extract_pr_file_diff_reads_a_file_past_the_whole_diff_cap() {
        let mut raw = String::from(
            "diff --git a/big.txt b/big.txt\n--- a/big.txt\n+++ b/big.txt\n@@ -0,0 +1,20000 @@\n",
        );
        while raw.len() <= MAX_PR_DIFF_BYTES {
            raw.push_str("+padding padding padding padding\n");
        }
        raw.push_str(
            "diff --git a/last.ts b/last.ts\n--- a/last.ts\n+++ b/last.ts\n@@ -1 +1 @@\n-a\n+b\n",
        );
        assert!(!parse_pr_diff(7, &raw).patch.contains("last.ts"));

        let last = extract_pr_file_diff(7, &raw, "last.ts", MAX_PR_FILE_DIFF_BYTES);
        assert!(last.found && !last.truncated);
        assert!(last.patch.starts_with("diff --git a/last.ts b/last.ts\n"));
        assert!(last.patch.ends_with("-a\n+b\n"));

        let capped = extract_pr_file_diff(7, &raw, "big.txt", 2048);
        assert!(capped.found && capped.truncated);
        assert!(capped.patch.len() <= 2048);
        assert!(capped.total_bytes > MAX_PR_DIFF_BYTES);

        let missing = extract_pr_file_diff(7, &raw, "ast.ts", MAX_PR_FILE_DIFF_BYTES);
        assert!(!missing.found && missing.patch.is_empty());
    }

    #[test]
    fn extract_pr_file_diff_matches_the_new_name_only() {
        // `old.ts` was renamed and a new file took its name; `x` is also the
        // tail of a longer name that contains " b/".
        let raw = concat!(
            "diff --git a/old.ts b/new name.ts\nsimilarity index 90%\n",
            "rename from old.ts\nrename to new name.ts\n@@ -1 +1 @@\n-1\n+renamed\n",
            "diff --git a/old.ts b/old.ts\nnew file mode 100644\n@@ -0,0 +1 @@\n+fresh\n",
            "diff --git a/a b/x b/a b/x\n@@ -1 +1 @@\n-1\n+decoy\n",
            "diff --git a/x b/x\n@@ -1 +1 @@\n-diff --git a/y b/y\n+plain\n",
            "diff --git \"a/caf\\303\\251.ts\" \"b/caf\\303\\251.ts\"\n@@ -1 +1 @@\n-1\n+quoted\n",
            "diff --git a/link b/link\ndeleted file mode 120000\n@@ -1 +0,0 @@\n-target\n",
            "diff --git a/link b/link\nnew file mode 100644\n@@ -0,0 +1 @@\n+contents\n",
        );
        let patch = |path: &str| extract_pr_file_diff(7, raw, path, 4096).patch;

        assert!(patch("new name.ts").ends_with("+renamed\n"));
        assert!(patch("old.ts").ends_with("+fresh\n"));
        assert!(!patch("old.ts").contains("renamed"));
        assert!(patch("a b/x").ends_with("+decoy\n"));
        assert!(patch("x").ends_with("+plain\n"));
        assert!(!patch("x").contains("decoy"));
        assert_eq!(patch("y"), "");
        assert!(patch("caf\u{e9}.ts").ends_with("+quoted\n"));
        // A symlink replaced by a file is a deletion and an addition.
        assert!(patch("link").contains("-target\n") && patch("link").ends_with("+contents\n"));
    }

    #[test]
    fn large_600kib_pr_fixture_preserves_trailing_file_past_whole_diff_cap() {
        let mut raw = String::from(
            "diff --git a/generated/bundle.js b/generated/bundle.js\n--- a/generated/bundle.js\n+++ b/generated/bundle.js\n@@ -0,0 +1,15000 @@\n",
        );
        while raw.len() < 600 * 1024 {
            raw.push_str("+const generatedPayloadLine = '0123456789abcdef0123456789abcdef';\n");
        }
        raw.push_str(
            "diff --git a/src/trailing_review.rs b/src/trailing_review.rs\n--- a/src/trailing_review.rs\n+++ b/src/trailing_review.rs\n@@ -1,2 +1,3 @@\n fn keep() {}\n+fn trailing_fix() -> bool { true }\n fn end() {}\n",
        );

        let whole = parse_pr_diff(404, &raw);
        assert!(whole.truncated);
        assert!(whole.total_bytes >= 600 * 1024);
        assert!(!whole.patch.contains("trailing_review.rs"));

        let trailing =
            extract_pr_file_diff(404, &raw, "src/trailing_review.rs", MAX_PR_FILE_DIFF_BYTES);
        assert!(trailing.found);
        assert!(!trailing.truncated);
        assert!(trailing
            .patch
            .contains("+fn trailing_fix() -> bool { true }"));
    }

    #[test]
    fn pr_files_page_preserves_blob_sha_and_missing_patch_metadata() {
        let raw = serde_json::to_vec(&serde_json::json!([
            {
                "sha": "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
                "filename": "src/lib.rs",
                "status": "modified",
                "additions": 12,
                "deletions": 4,
                "patch": "@@ -1 +1 @@\n-old\n+new"
            },
            {
                "sha": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b",
                "filename": "assets/generated.json",
                "status": "added",
                "additions": 8500,
                "deletions": 0
            }
        ]))
        .unwrap();
        let page = parse_pr_files_page(55, 1, &raw).unwrap();
        assert_eq!(page.files.len(), 2);
        assert_eq!(
            page.files[0].sha,
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        assert!(page.files[0].patch.is_some());
        assert_eq!(
            page.files[1].sha,
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b"
        );
        assert_eq!(page.files[1].patch, None);
        assert_eq!(page.files[1].additions, 8500);
    }

    #[test]
    fn pr_commits_and_compare_endpoints_and_parsers_work() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        };
        assert_eq!(
            pr_commits_endpoint(&remote, 42, 1),
            "repos/acme/waylode/pulls/42/commits?per_page=100&page=1"
        );
        assert_eq!(
            pr_compare_endpoint(&remote, "aaaa111", "bbbb222"),
            "repos/acme/waylode/compare/aaaa111...bbbb222"
        );

        let commits_raw = serde_json::to_vec(&serde_json::json!([
            {
                "sha": "1111111222222233333334444444555555566666",
                "commit": {
                    "message": "feat: first commit\n\nbody line",
                    "author": { "name": "Alice", "date": "2026-01-01T10:00:00Z" }
                },
                "author": { "login": "alice" },
                "parents": [{ "sha": "0000000111111122222223333333444444455555" }]
            }
        ]))
        .unwrap();
        let report = parse_pr_commits(42, &commits_raw).unwrap();
        assert_eq!(report.number, 42);
        assert!(!report.truncated);
        assert_eq!(report.commits.len(), 1);
        assert_eq!(report.commits[0].short_sha, "1111111");
        assert_eq!(report.commits[0].message_subject, "feat: first commit");
        assert_eq!(report.commits[0].author_login, "alice");
        assert_eq!(report.commits[0].parents.len(), 1);

        let compare_raw = serde_json::to_vec(&serde_json::json!({
            "total_commits": 2,
            "ahead_by": 2,
            "behind_by": 0,
            "files": [
                {
                    "sha": "deadbeef1234",
                    "filename": "src/auth.ts",
                    "status": "modified",
                    "additions": 3,
                    "deletions": 1,
                    "patch": "@@ -1 +1 @@\n-a\n+b"
                }
            ]
        }))
        .unwrap();
        let cmp = parse_pr_compare("aaaa111", "bbbb222", &compare_raw).unwrap();
        assert_eq!(cmp.total_commits, 2);
        assert!(!cmp.truncated);
        assert_eq!(cmp.files.len(), 1);
        assert_eq!(cmp.files[0].sha, "deadbeef1234");
    }

    #[test]
    fn pr_file_content_endpoint_decodes_base64_and_detects_binary() {
        use base64::Engine;
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        };
        assert_eq!(
            pr_file_content_endpoint(&remote, "src/my file.ts", "abc1234").unwrap(),
            "repos/acme/waylode/contents/src/my%20file.ts?ref=abc1234"
        );
        assert_eq!(
            pr_git_blob_endpoint(&remote, "deadbeef1234").unwrap(),
            "repos/acme/waylode/git/blobs/deadbeef1234"
        );
        assert!(pr_file_content_endpoint(&remote, "../etc/passwd", "main").is_err());
        assert!(pr_git_blob_endpoint(&remote, "not-a-hex-sha!").is_err());

        let text_b64 = base64::engine::general_purpose::STANDARD.encode("line 1\nline 2\n");
        let text_raw = serde_json::to_vec(&serde_json::json!({
            "sha": "deadbeef",
            "size": 14,
            "encoding": "base64",
            "content": format!("{text_b64}\n")
        }))
        .unwrap();
        let decoded = parse_pr_file_content("src/a.ts", "main", &text_raw).unwrap();
        assert!(!decoded.is_binary);
        assert!(!decoded.truncated);
        assert_eq!(decoded.content, "line 1\nline 2\n");

        let bin_b64 =
            base64::engine::general_purpose::STANDARD.encode([0x89, b'P', b'N', b'G', 0x00, 0x01]);
        let bin_raw = serde_json::to_vec(&serde_json::json!({
            "sha": "cafebabe",
            "size": 6,
            "encoding": "base64",
            "content": bin_b64
        }))
        .unwrap();
        let binary = parse_pr_file_content("logo.png", "main", &bin_raw).unwrap();
        assert!(binary.is_binary);
        assert!(binary.content.is_empty());

        let omitted = serde_json::to_vec(&serde_json::json!({
            "sha": "cafebabe",
            "size": 3_000_000,
            "encoding": "none",
            "content": ""
        }))
        .unwrap();
        assert!(parse_pr_file_content("big.txt", "main", &omitted).is_err());
    }

    #[test]
    fn parse_pr_view_extracts_structured_checks_and_check_run_ids() {
        let json = serde_json::json!({
            "number": 42,
            "title": "Add PR preflight",
            "body": "Body",
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/acme/repo/pull/42",
            "headRefName": "feat/preflight",
            "baseRefName": "main",
            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "cargo-test",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/repo/actions/runs/999/job/123456789",
                    "workflowName": "CI",
                    "startedAt": "2026-06-01T10:00:00Z",
                    "completedAt": "2026-06-01T10:02:00Z"
                },
                {
                    "__typename": "StatusContext",
                    "context": "vercel/preview",
                    "state": "SUCCESS",
                    "targetUrl": "https://vercel.example/deploy/1",
                    "description": "Preview ready"
                }
            ]
        });
        let detail = parse_pr_view(json.to_string().as_bytes()).unwrap();
        assert_eq!(detail.ci_status, "failure");
        assert_eq!(detail.checks.len(), 2);

        // A CheckRun keeps its lifecycle fields and the run id taken from its
        // job URL, which is what annotation fetches key on.
        assert_eq!(detail.checks[0].name, "cargo-test");
        assert_eq!(detail.checks[0].status, "COMPLETED");
        assert_eq!(detail.checks[0].conclusion, "FAILURE");
        assert_eq!(detail.checks[0].bucket, "fail");
        assert_eq!(detail.checks[0].check_run_id, Some(123456789));
        assert_eq!(detail.checks[0].workflow_name, "CI");

        // A StatusContext carries only `state`: it reads as a completed check
        // with that verdict, its target URL, and no run id to fetch.
        assert_eq!(detail.checks[1].name, "vercel/preview");
        assert_eq!(detail.checks[1].status, "COMPLETED");
        assert_eq!(detail.checks[1].conclusion, "SUCCESS");
        assert_eq!(detail.checks[1].bucket, "pass");
        assert_eq!(detail.checks[1].check_run_id, None);
        assert_eq!(
            detail.checks[1].details_url,
            "https://vercel.example/deploy/1"
        );

        assert_eq!(
            extract_check_run_id_from_url(
                "https://github.com/acme/repo/runs/987654321?check_suite_focus=true"
            ),
            Some(987654321)
        );
        assert_eq!(
            extract_check_run_id_from_url(
                "https://github.com/acme/repo/actions/runs/111/job/222333"
            ),
            Some(222333)
        );
        assert_eq!(
            extract_check_run_id_from_url("https://example.com/status"),
            None
        );
    }

    #[test]
    fn parse_check_run_annotations_maps_and_bounds_entries() {
        let json = serde_json::json!([
            {
                "path": "src/main.rs",
                "start_line": 12,
                "end_line": 14,
                "annotation_level": "failure",
                "title": "clippy::unwrap_used",
                "message": "used unwrap() on Result"
            },
            {
                "path": "src/lib.rs",
                "start_line": 5,
                "end_line": 5,
                "annotation_level": "warning",
                "title": null,
                "message": "unused import"
            }
        ]);
        let report = parse_check_run_annotations(77, json.to_string().as_bytes()).unwrap();
        assert!(report.available);
        assert_eq!(report.check_run_id, 77);
        assert_eq!(report.error, None);
        assert!(!report.truncated);
        let anns = report.annotations;
        assert_eq!(anns.len(), 2);
        assert_eq!(anns[0].path, "src/main.rs");
        assert_eq!(anns[0].start_line, 12);
        assert_eq!(anns[0].end_line, 14);
        assert_eq!(anns[0].annotation_level, "failure");
        assert_eq!(anns[0].title, "clippy::unwrap_used");
        // A null title is carried as empty text, not dropped with its entry.
        assert_eq!(anns[1].title, "");
        assert_eq!(anns[1].message, "unused import");
    }

    fn synthetic_annotation_page(count: usize, start_index: usize) -> Vec<u8> {
        let items: Vec<Value> = (0..count)
            .map(|i| {
                let idx = start_index + i;
                serde_json::json!({
                    "path": format!("src/file_{idx}.rs"),
                    "start_line": idx + 1,
                    "end_line": idx + 1,
                    "annotation_level": "failure",
                    "title": format!("err-{idx}"),
                    "message": format!("diagnostic {idx}")
                })
            })
            .collect();
        serde_json::to_vec(&items).unwrap()
    }

    #[test]
    fn collect_check_run_annotations_skips_page_two_when_under_limit() {
        let mut calls = Vec::new();
        let report = collect_check_run_annotations(77, |per_page, page| {
            calls.push((per_page, page));
            Ok(synthetic_annotation_page(2, 0))
        });
        assert_eq!(calls, vec![(MAX_CHECK_RUN_ANNOTATIONS, 1)]);
        assert!(report.available);
        assert_eq!(report.check_run_id, 77);
        assert_eq!(report.annotations.len(), 2);
        assert!(!report.truncated);
        assert_eq!(report.error, None);
    }

    #[test]
    fn collect_check_run_annotations_exact_page_with_empty_page_two_is_not_truncated() {
        let mut calls = Vec::new();
        let report = collect_check_run_annotations(88, |per_page, page| {
            calls.push((per_page, page));
            match page {
                1 => Ok(synthetic_annotation_page(MAX_CHECK_RUN_ANNOTATIONS, 0)),
                2 => Ok(b"[]".to_vec()),
                other => panic!("unexpected page {other}"),
            }
        });
        assert_eq!(
            calls,
            vec![
                (MAX_CHECK_RUN_ANNOTATIONS, 1),
                (MAX_CHECK_RUN_ANNOTATIONS, 2)
            ]
        );
        assert!(report.available);
        assert_eq!(report.check_run_id, 88);
        assert_eq!(report.annotations.len(), MAX_CHECK_RUN_ANNOTATIONS);
        assert!(!report.truncated);
        assert_eq!(report.error, None);
    }

    #[test]
    fn collect_check_run_annotations_probes_page_two_and_marks_truncated() {
        let mut calls = Vec::new();
        let report = collect_check_run_annotations(99, |per_page, page| {
            calls.push((per_page, page));
            match page {
                1 => Ok(synthetic_annotation_page(MAX_CHECK_RUN_ANNOTATIONS, 0)),
                2 => Ok(synthetic_annotation_page(1, MAX_CHECK_RUN_ANNOTATIONS)),
                other => panic!("unexpected page {other}"),
            }
        });
        assert_eq!(
            calls,
            vec![
                (MAX_CHECK_RUN_ANNOTATIONS, 1),
                (MAX_CHECK_RUN_ANNOTATIONS, 2)
            ]
        );
        assert!(report.available);
        assert_eq!(report.check_run_id, 99);
        assert_eq!(report.annotations.len(), MAX_CHECK_RUN_ANNOTATIONS);
        assert!(report.truncated);
        assert_eq!(report.error, None);
    }

    #[test]
    fn collect_check_run_annotations_keeps_page_one_when_page_two_probe_fails() {
        let mut calls = Vec::new();
        let report = collect_check_run_annotations(101, |per_page, page| {
            calls.push((per_page, page));
            match page {
                1 => Ok(synthetic_annotation_page(MAX_CHECK_RUN_ANNOTATIONS, 0)),
                2 => Err("transient GitHub API 502".to_string()),
                other => panic!("unexpected page {other}"),
            }
        });
        assert_eq!(
            calls,
            vec![
                (MAX_CHECK_RUN_ANNOTATIONS, 1),
                (MAX_CHECK_RUN_ANNOTATIONS, 2)
            ]
        );
        assert!(report.available);
        assert_eq!(report.check_run_id, 101);
        assert_eq!(report.annotations.len(), MAX_CHECK_RUN_ANNOTATIONS);
        assert!(!report.truncated);
        assert_eq!(report.error, None);
    }

    /// Moved from `tests/pr_preflight_order_mcp.rs`, which could not reach these
    /// `pub(crate)` parsers. An Actions `detailsUrl` carries both the workflow run
    /// and the job id; the job id is the check run's id.
    #[test]
    fn structured_checks_take_the_job_id_and_keep_status_contexts() {
        let raw = serde_json::json!({
            "number": 7,
            "title": "PR checks",
            "body": "",
            "state": "OPEN",
            "isDraft": false,
            "url": "https://github.com/acme/repo/pull/7",
            "headRefName": "feat/checks",
            "baseRefName": "main",
            "headRefOid": "1111111111111111111111111111111111111111",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "unit-tests",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/repo/actions/runs/55/job/777888",
                    "workflowName": "CI"
                },
                {
                    "__typename": "StatusContext",
                    "context": "deploy/preview",
                    "state": "SUCCESS",
                    "targetUrl": "https://preview.example/7",
                    "description": "Deployed"
                }
            ]
        });
        let detail = parse_pr_view(raw.to_string().as_bytes()).unwrap();
        assert_eq!(detail.checks.len(), 2);
        assert_eq!(detail.checks[0].check_run_id, Some(777888));
        assert_eq!(detail.checks[0].bucket, "fail");
        assert_eq!(detail.checks[1].name, "deploy/preview");
        assert_eq!(detail.checks[1].check_run_id, None);
        assert_eq!(detail.checks[1].bucket, "pass");
        assert_eq!(
            extract_check_run_id_from_url("https://github.com/acme/repo/runs/4242"),
            Some(4242)
        );
        assert_eq!(
            extract_check_run_id_from_url("https://github.com/acme/repo/runs/0"),
            None
        );
    }

    #[test]
    fn build_radar_check_request_formats_clean_colliding_and_incomplete_payloads() {
        use crate::engine::agent_bus::{
            ClaimConflict, OdbPairConflict, ParallelAgentRadarReport, RadarScanError,
            SemanticLaneConflict,
        };

        let remote = GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "repo".to_string(),
        };
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let base_report = ParallelAgentRadarReport {
            worktrees_scanned: 3,
            worktrees_unscanned: 0,
            lanes_registered: 2,
            csr_graph_available: true,
            csr_generation: Some(4),
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: None,
            gate_verdict: None,
        };
        let opts = RadarCheckOptions::default();

        // 1. Clean report -> Check Run `success` & Commit Status `success`.
        let clean_cr = build_radar_check_request(
            &remote,
            sha,
            &base_report,
            RadarCheckTarget::CheckRun,
            &opts,
        )
        .expect("clean check run");
        assert_eq!(clean_cr.endpoint, "repos/acme/repo/check-runs");
        assert!(clean_cr.argv.contains(&"--method".to_string()));
        assert!(clean_cr.argv.contains(&"POST".to_string()));
        assert!(clean_cr.argv.contains(&"--input".to_string()));
        assert_eq!(clean_cr.payload["name"], "waylode/collision-radar");
        assert_eq!(clean_cr.payload["head_sha"], sha);
        assert_eq!(clean_cr.payload["status"], "completed");
        assert_eq!(clean_cr.payload["conclusion"], "success");

        let clean_cs = build_radar_check_request(
            &remote,
            sha,
            &base_report,
            RadarCheckTarget::CommitStatus,
            &opts,
        )
        .expect("clean commit status");
        assert_eq!(clean_cs.endpoint, format!("repos/acme/repo/statuses/{sha}"));
        assert_eq!(clean_cs.payload["context"], "waylode/collision-radar");
        assert_eq!(clean_cs.payload["state"], "success");
        assert!(clean_cs.payload["description"].as_str().unwrap().len() <= 140);

        // 2. Colliding report -> `failure` with ODB, claim, and semantic details.
        let mut colliding = base_report.clone();
        colliding.odb_merge_conflicts.push(OdbPairConflict {
            worktree_a: "/tmp/a".into(),
            branch_a: Some("feat/a".into()),
            worktree_b: "/tmp/b".into(),
            branch_b: Some("feat/b".into()),
            state: "conflict".into(),
            paths: vec!["src/main.rs".into()],
            paths_total: 1,
            reason: None,
        });
        colliding.claim_conflicts.push(ClaimConflict {
            agent_a: "alice".into(),
            branch_a: "feat/a".into(),
            agent_b: "bob".into(),
            branch_b: "feat/b".into(),
            overlapping_files: vec!["src/main.rs".into()],
            overlapping_symbols: vec!["run".into()],
        });
        colliding.semantic_conflicts.push(SemanticLaneConflict {
            worktree_a: "/tmp/a".into(),
            branch_a: Some("feat/a".into()),
            worktree_b: "/tmp/b".into(),
            branch_b: Some("feat/b".into()),
            relation: "caller_callee_1hop".into(),
            direct_dirty_node_overlap: 1,
            caller_callee_linked_nodes: 2,
        });

        let fail_cr =
            build_radar_check_request(&remote, sha, &colliding, RadarCheckTarget::CheckRun, &opts)
                .expect("colliding check run");
        assert_eq!(fail_cr.payload["conclusion"], "failure");
        let text = fail_cr.payload["output"]["text"].as_str().unwrap();
        assert!(text.contains("src/main.rs"), "{text}");
        assert!(text.contains("alice"), "{text}");
        assert!(text.contains("caller_callee_1hop"), "{text}");

        let fail_cs = build_radar_check_request(
            &remote,
            sha,
            &colliding,
            RadarCheckTarget::CommitStatus,
            &opts,
        )
        .expect("colliding commit status");
        assert_eq!(fail_cs.payload["state"], "failure");

        // 2b. Report with `gate_verdict` from `--fail-on odb`: advisory claim/semantic conflicts
        //     publish as `success` without failing the PR check.
        let mut advisory_only = base_report.clone();
        advisory_only.claim_conflicts.push(ClaimConflict {
            agent_a: "alice".into(),
            branch_a: "feat/a".into(),
            agent_b: "bob".into(),
            branch_b: "feat/b".into(),
            overlapping_files: vec!["src/main.rs".into()],
            overlapping_symbols: vec!["run".into()],
        });
        advisory_only.semantic_conflicts.push(SemanticLaneConflict {
            worktree_a: "/tmp/a".into(),
            branch_a: Some("feat/a".into()),
            worktree_b: "/tmp/b".into(),
            branch_b: Some("feat/b".into()),
            relation: "caller_callee_1hop".into(),
            direct_dirty_node_overlap: 0,
            caller_callee_linked_nodes: 1,
        });
        advisory_only.gate_verdict = Some(crate::engine::agent_bus::RadarGateVerdict {
            fail_on: vec!["odb".to_string()],
            fail_on_incomplete: false,
            failed_layers: Vec::new(),
            blocking_conflicts: 0,
            advisory_conflicts: 2,
            blocking_by_layer: crate::engine::agent_bus::RadarLayerCounts::default(),
            advisory_by_layer: crate::engine::agent_bus::RadarLayerCounts {
                claim: 1,
                semantic: 1,
                odb: 0,
            },
            incomplete: false,
            decision: crate::engine::agent_bus::RadarGateDecision::Pass,
        });
        let adv_cr = build_radar_check_request(
            &remote,
            sha,
            &advisory_only,
            RadarCheckTarget::CheckRun,
            &opts,
        )
        .expect("advisory check run");
        assert_eq!(adv_cr.payload["conclusion"], "success");
        assert!(adv_cr.payload["output"]["title"]
            .as_str()
            .unwrap()
            .contains("advisory"));
        let adv_cs = build_radar_check_request(
            &remote,
            sha,
            &advisory_only,
            RadarCheckTarget::CommitStatus,
            &opts,
        )
        .expect("advisory commit status");
        assert_eq!(adv_cs.payload["state"], "success");

        // 3. Incomplete report -> `neutral` / `error` by default, `failure` when fail_on_incomplete=true.
        let mut incomplete = base_report;
        incomplete.truncated = true;
        incomplete.scan_errors.push(RadarScanError {
            worktree: "/tmp/c".into(),
            error: "scan budget exhausted".into(),
        });

        let inc_cr =
            build_radar_check_request(&remote, sha, &incomplete, RadarCheckTarget::CheckRun, &opts)
                .expect("incomplete check run");
        assert_eq!(inc_cr.payload["conclusion"], "neutral");

        let inc_cs = build_radar_check_request(
            &remote,
            sha,
            &incomplete,
            RadarCheckTarget::CommitStatus,
            &opts,
        )
        .expect("incomplete commit status");
        assert_eq!(inc_cs.payload["state"], "error");

        let strict_opts = RadarCheckOptions {
            fail_on_incomplete: true,
            ..RadarCheckOptions::default()
        };
        let strict_cr = build_radar_check_request(
            &remote,
            sha,
            &incomplete,
            RadarCheckTarget::CheckRun,
            &strict_opts,
        )
        .expect("strict incomplete check run");
        assert_eq!(strict_cr.payload["conclusion"], "failure");

        // 4. Enterprise host pins --hostname and invalid SHA is rejected.
        let ghe = GitHubRepoRef {
            host: "git.example.com".to_string(),
            owner: "acme".to_string(),
            name: "repo".to_string(),
        };
        let ghe_req =
            build_radar_check_request(&ghe, sha, &colliding, RadarCheckTarget::CheckRun, &opts)
                .expect("ghe check run");
        assert!(ghe_req.argv.contains(&"--hostname".to_string()));
        assert!(ghe_req.argv.contains(&"git.example.com".to_string()));

        assert!(build_radar_check_request(
            &remote,
            "not-a-sha!",
            &colliding,
            RadarCheckTarget::CheckRun,
            &opts
        )
        .is_err());
    }

    #[test]
    fn publish_radar_pr_check_with_transport_falls_back_from_check_run_to_commit_status() {
        use crate::engine::agent_bus::{OdbPairConflict, ParallelAgentRadarReport};

        let remote = GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "repo".to_string(),
        };
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let report = ParallelAgentRadarReport {
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            lanes_registered: 0,
            csr_graph_available: false,
            csr_generation: None,
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: vec![OdbPairConflict {
                worktree_a: "/tmp/a".into(),
                branch_a: Some("feat/pr-1".into()),
                worktree_b: "peer-ref:refs/waylode/pr/2/head".into(),
                branch_b: Some("refs/waylode/pr/2/head".into()),
                state: "conflict".into(),
                paths: vec!["src/lib.rs".into()],
                paths_total: 1,
                reason: None,
            }],
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: None,
            gate_verdict: None,
        };
        let opts = RadarCheckOptions::default();

        let mut seen_endpoints = Vec::new();
        let outcome = publish_radar_pr_check_with_transport(&remote, sha, &report, &opts, |req| {
            seen_endpoints.push(req.endpoint.clone());
            if req.endpoint.ends_with("/check-runs") {
                assert_eq!(req.payload["conclusion"], "failure");
                Err(CommandError::plain(
                    "403 Resource not accessible by integration",
                ))
            } else {
                assert_eq!(req.payload["state"], "failure");
                assert_eq!(req.payload["context"], "waylode/collision-radar");
                Ok(serde_json::json!({ "id": 99, "state": "failure" }))
            }
        })
        .expect("commit status fallback should succeed");

        assert_eq!(
            seen_endpoints,
            vec![
                "repos/acme/repo/check-runs".to_string(),
                format!("repos/acme/repo/statuses/{sha}"),
            ]
        );
        assert_eq!(outcome.target, RadarCheckTarget::CommitStatus);
        assert!(outcome
            .fallback_from_error
            .as_deref()
            .is_some_and(|e| e.contains("403")));
        assert_eq!(outcome.response["id"], 99);
    }

    #[test]
    fn an_unread_code_map_fails_the_check_only_under_fail_on_incomplete() {
        use crate::engine::agent_bus::ParallelAgentRadarReport;

        let remote = GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "repo".to_string(),
        };
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let report = ParallelAgentRadarReport {
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            lanes_registered: 0,
            csr_graph_available: false,
            csr_generation: None,
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: Some("could not read /home/someone/map".into()),
            gate_verdict: None,
        };
        for (fail_on_incomplete, expected) in [(false, "success"), (true, "failure")] {
            let opts = RadarCheckOptions {
                fail_on_incomplete,
                ..RadarCheckOptions::default()
            };
            publish_radar_pr_check_with_transport(&remote, sha, &report, &opts, |req| {
                assert_eq!(req.payload["conclusion"], expected);
                let summary = req.payload["output"]["summary"]
                    .as_str()
                    .unwrap_or_default();
                assert!(summary.starts_with("Symbols not checked."), "{summary}");
                assert!(!summary.contains("semantic"), "{summary}");
                let title = req.payload["output"]["title"].as_str().unwrap_or_default();
                assert!(!title.contains("clean"), "{title}");
                let text = req.payload["output"]["text"].as_str().unwrap_or_default();
                assert!(text.contains("Not checked"), "{text}");
                assert!(!text.contains("/home/someone"), "{text}");
                Ok(serde_json::json!({ "id": 1 }))
            })
            .expect("publish");
        }

        let advisory = ParallelAgentRadarReport {
            gate_verdict: Some(crate::engine::agent_bus::RadarGateVerdict {
                fail_on: vec!["odb".into()],
                fail_on_incomplete: false,
                failed_layers: Vec::new(),
                blocking_conflicts: 0,
                advisory_conflicts: 1,
                blocking_by_layer: Default::default(),
                advisory_by_layer: Default::default(),
                incomplete: false,
                decision: crate::engine::agent_bus::RadarGateDecision::Pass,
            }),
            ..report
        };
        let opts = RadarCheckOptions::default();
        publish_radar_pr_check_with_transport(&remote, sha, &advisory, &opts, |req| {
            assert_eq!(
                req.payload["output"]["title"],
                "Collision radar passed (1 advisory conflict(s)), symbols not checked"
            );
            Ok(serde_json::json!({ "id": 1 }))
        })
        .expect("publish");
    }

    #[test]
    fn pr_action_argv_emits_custom_head_reviewers_labels_and_assignees() {
        let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect();
        let create_with =
            |reviewers: &[&str], labels: &[&str], assignees: &[&str]| PrAction::Create {
                title: "Upgrade PR composer".into(),
                body: "Detailed body".into(),
                base: "main".into(),
                draft: false,
                override_preflight: false,
                override_reason: None,
                head: Some("feat/composer".into()),
                head_remote: None,
                reviewers: words(reviewers),
                labels: words(labels),
                assignees: words(assignees),
            };
        let reviewers = ["octocat", "acme/platform"];
        let labels = ["enhancement", "good first issue"];
        let create = create_with(&reviewers, &labels, &["hubot"]);
        let argv = pr_action_argv(&acme(), &create, Some("other-branch")).unwrap();
        assert_eq!(
            argv,
            [
                "gh",
                "pr",
                "create",
                "--title",
                "Upgrade PR composer",
                "--body",
                "Detailed body",
                "--base",
                "main",
                "--head",
                "feat/composer",
                "--reviewer",
                "octocat",
                "--reviewer",
                "acme/platform",
                "--label",
                "enhancement",
                "--label",
                "good first issue",
                "--assignee",
                "hubot",
                "--repo",
                "acme/gitpulse",
            ]
        );

        // Reject flag-injection attempts in reviewers, labels, assignees, and head.
        for bad in [
            create_with(&["--admin"], &labels, &["hubot"]),
            create_with(&reviewers, &["-flag"], &["hubot"]),
            create_with(&reviewers, &labels, &["--evil"]),
        ] {
            assert!(pr_action_argv(&acme(), &bad, None).is_err());
        }
    }

    #[test]
    fn parse_pr_list_populates_diff_stats_author_labels_and_check_counts() {
        let payload = serde_json::json!([
            {
                "number": 42,
                "title": "Add inbox",
                "state": "OPEN",
                "headRefName": "feat/inbox",
                "headRefOid": "abc123",
                "baseRefName": "main",
                "url": "https://github.com/acme/gitpulse/pull/42",
                "isDraft": false,
                "reviewDecision": "APPROVED",
                "author": { "login": "ada" },
                "additions": 120,
                "deletions": 15,
                "changedFiles": 4,
                "labels": [{ "name": "ui" }, { "name": "priority:high" }],
                "assignees": [{ "login": "grace" }],
                "statusCheckRollup": [
                    { "conclusion": "SUCCESS", "status": "COMPLETED" },
                    { "conclusion": "SUCCESS", "status": "COMPLETED" },
                    { "conclusion": "FAILURE", "status": "COMPLETED" },
                    { "status": "IN_PROGRESS" }
                ]
            }
        ]);
        let (prs, truncated) = parse_pr_list(payload.to_string().as_bytes(), 10).unwrap();
        assert!(!truncated);
        assert_eq!(prs.len(), 1);
        let pr = &prs[0];
        assert_eq!(pr.additions, Some(120));
        assert_eq!(pr.deletions, Some(15));
        assert_eq!(pr.changed_files, Some(4));
        assert_eq!(pr.author, "ada");
        assert_eq!(pr.labels, vec!["ui", "priority:high"]);
        assert_eq!(pr.checks_passed, 2);
        assert_eq!(pr.checks_failed, 1);
        assert_eq!(pr.checks_pending, 1);
        assert_eq!(pr.checks_total, 4);
        assert_eq!(pr.ci_status, "failure");
    }

    #[test]
    fn parse_pr_search_results_maps_valid_rows_and_rejects_malformed() {
        let payload = serde_json::json!([
            {
                "repository": { "nameWithOwner": "acme/web" },
                "number": 108,
                "title": "Fix\u{202E} navbar",
                "state": "open",
                "isDraft": true,
                "author": { "login": "ada" },
                "updatedAt": "2026-12-20T10:00:00Z",
                "url": "https://github.com/acme/web/pull/108"
            }
        ]);
        let rows = parse_pr_search_results(payload.to_string().as_bytes()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].repo_slug, "acme/web");
        assert_eq!(rows[0].number, 108);
        assert_eq!(rows[0].title, "Fix navbar");
        assert_eq!(rows[0].state, "open");
        assert!(rows[0].is_draft);
        assert_eq!(rows[0].author, "ada");
        assert_eq!(rows[0].updated_at, "2026-12-20T10:00:00Z");

        // Malformed JSON and missing required fields must be rejected.
        assert!(parse_pr_search_results(b"not-json").is_err());
        assert!(parse_pr_search_results(
            br#"[{"number":1,"title":"x","url":"https://x","repository":{"nameWithOwner":""}}]"#
        )
        .is_err());
        assert!(parse_pr_search_results(
            br#"[{"number":0,"title":"x","url":"https://x","repository":{"nameWithOwner":"a/b"}}]"#
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pr_templates_are_never_read_through_a_symlink() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("private.md"), "outside secret").unwrap();
        let repo = crate::test_support::git_repo();
        let root = repo.path();
        std::fs::write(root.join(".env"), "TOKEN=inside secret").unwrap();
        std::fs::create_dir_all(root.join(".github/PULL_REQUEST_TEMPLATE")).unwrap();
        std::fs::create_dir(root.join("docs")).unwrap();
        // A file outside the checkout, an untracked file inside it, and a list.
        symlink(
            outside.path().join("private.md"),
            root.join(".github/pull_request_template.md"),
        )
        .unwrap();
        symlink(
            root.join(".env"),
            root.join("docs/pull_request_template.md"),
        )
        .unwrap();
        let folder = root.join(".github/PULL_REQUEST_TEMPLATE");
        symlink(outside.path().join("private.md"), folder.join("linked.md")).unwrap();
        std::fs::write(folder.join("bug_fix.md"), "## Bug").unwrap();
        std::fs::write(folder.join("notes.txt"), "not a template").unwrap();

        let found = list_pr_templates(&root.to_string_lossy()).unwrap();
        assert_eq!(
            found,
            [PrTemplateInfo {
                name: "bug fix".into(),
                path: ".github/PULL_REQUEST_TEMPLATE/bug_fix.md".into(),
                content: "## Bug".into(),
            }]
        );

        // The folder itself a link out of the checkout.
        std::fs::remove_dir_all(root.join(".github")).unwrap();
        std::fs::create_dir(outside.path().join("PULL_REQUEST_TEMPLATE")).unwrap();
        std::fs::write(
            outside.path().join("PULL_REQUEST_TEMPLATE/a.md"),
            "outside secret",
        )
        .unwrap();
        symlink(outside.path(), root.join(".github")).unwrap();
        assert_eq!(list_pr_templates(&root.to_string_lossy()).unwrap(), []);
    }

    #[test]
    fn a_large_pr_template_is_read_up_to_the_cap() {
        let repo = crate::test_support::git_repo();
        std::fs::create_dir(repo.path().join(".github")).unwrap();
        std::fs::write(
            repo.path().join(".github/pull_request_template.md"),
            "x".repeat(MAX_PR_TEMPLATE_BYTES + 10),
        )
        .unwrap();
        let found = list_pr_templates(&repo.path().to_string_lossy()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content.len(), MAX_PR_TEMPLATE_BYTES);
    }

    /// `feat` is cut from a fetched `origin/main` that is ahead of the local
    /// `main`: only its own commits are its text.
    #[test]
    fn a_draft_from_commits_starts_at_the_fetched_base() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().to_string_lossy().to_string();
        let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
        let commit = |subject: &str| git(&["commit", "--allow-empty", "-q", "-m", subject]);
        git(&["remote", "add", "origin", "https://github.com/me/app.git"]);
        commit("base");
        git(&["checkout", "-q", "-b", "feat"]);
        commit("merged by someone else");
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&["update-ref", "refs/remotes/origin/release", "HEAD"]);
        commit("mine");

        // `release` is only on the remote.
        for base in ["main", "release"] {
            let draft = fill_pr_draft_from_commits(&root, base, "feat").unwrap();
            assert_eq!((draft.title.as_str(), draft.commit_count), ("mine", 1));
            assert!(!draft.truncated);
            let (_, from) = pr_draft_and_base(&root, base, "feat").unwrap();
            let preflight = pr_preflight::base_commit(repo.path(), base);
            assert_eq!(Some(from), preflight);
        }
        let missing = fill_pr_draft_from_commits(&root, "gone", "feat").unwrap_err();
        assert!(missing.contains("not in this checkout"), "{missing:?}");
    }

    #[test]
    fn a_draft_from_more_commits_than_it_lists_says_so() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().to_string_lossy().to_string();
        let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
        git(&["commit", "--allow-empty", "-q", "-m", "base"]);
        git(&["checkout", "-q", "-b", "feat"]);
        let commit = |n: usize| {
            let subject = format!("change {n}.");
            git(&["commit", "--allow-empty", "-q", "-m", &subject]);
        };
        (1..=MAX_PR_DRAFT_COMMITS).for_each(commit);
        let whole = fill_pr_draft_from_commits(&root, "main", "feat").unwrap();
        assert_eq!((whole.commit_count, whole.truncated), (50, false));

        commit(51);
        let cut = fill_pr_draft_from_commits(&root, "main", "feat").unwrap();
        assert_eq!((cut.commit_count, cut.truncated), (50, true));
        assert!(cut.body.contains("- change 51."), "{}", cut.body);
        assert!(!cut.body.contains("- change 1."), "{}", cut.body);
    }

    #[test]
    fn a_chosen_head_is_named_as_github_finds_it() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().to_string_lossy().to_string();
        for (name, url) in [
            ("origin", "https://github.com/me/app.git"),
            ("upstream", "https://github.com/acme/app.git"),
        ] {
            crate::test_support::git_in(repo.path(), &["remote", "add", name, url]);
        }
        let parent = parse_github_remote_url("https://github.com/acme/app.git").unwrap();
        let create = |head: Option<&str>| PrAction::Create {
            title: "t".into(),
            body: String::new(),
            base: "main".into(),
            draft: false,
            override_preflight: false,
            override_reason: None,
            head: head.map(String::from),
            head_remote: None,
            reviewers: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
        };
        let (named, branch) = resolve_create_head(&root, &parent, &create(Some("feat/b"))).unwrap();
        assert_eq!(branch, "feat/b");
        let argv = pr_action_argv(&parent, &named, None).unwrap();
        let at = argv.iter().position(|word| word == "--head").unwrap();
        assert_eq!(argv[at + 1], "me:feat/b", "the fork's owner is part of it");
        // Only a branch of this checkout can be checked before it is sent.
        assert!(resolve_create_head(&root, &parent, &create(Some("me:feat/b"))).is_err());
        assert!(resolve_create_head(&root, &parent, &PrAction::Close { number: 1 }).is_err());
    }

    /// GitHub opens no pull request into a branch of another repository, and says
    /// so only once the stack's branches are pushed.
    #[test]
    fn a_stack_base_in_another_repository_is_refused() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().to_string_lossy().to_string();
        let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
        for (name, url) in [
            ("origin", "https://github.com/me/app.git"),
            ("upstream", "https://github.com/acme/app.git"),
        ] {
            git(&["remote", "add", name, url]);
        }
        git(&["commit", "--allow-empty", "-q", "-m", "base"]);
        let parent = parse_github_remote_url("https://github.com/acme/app.git").unwrap();
        let check = |pushed_to| check_stack_base(&root, &parent, "feat/a", pushed_to);

        // Pushed in the same go.
        assert_eq!(check(Some("upstream")), Ok(()));
        let refused = check(Some("origin")).unwrap_err();
        assert!(refused.contains("pushes to me/app"), "{refused:?}");
        assert!(check(Some("gone")).is_err());

        // Pushed before: where it was last seen decides, and a branch below it
        // (`feat/a/b`) is another one.
        assert_eq!(check(None), Ok(()), "seen nowhere");
        let see = |tracked: &str| git(&["update-ref", tracked, "HEAD"]);
        see("refs/remotes/upstream/feat/a/b");
        see("refs/remotes/origin/feat/a");
        let refused = check(None).unwrap_err();
        assert!(refused.contains("on the remote `origin`"), "{refused:?}");
        git(&["update-ref", "-d", "refs/remotes/upstream/feat/a/b"]);
        see("refs/remotes/upstream/feat/a");
        assert_eq!(check(None), Ok(()));
    }

    /// `--head` names the branch on the remote it was pushed to, whatever git's
    /// configuration says about the branch.
    #[test]
    fn a_pushed_head_is_named_on_the_remote_it_was_pushed_to() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().to_string_lossy().to_string();
        let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
        git(&["remote", "add", "origin", "https://github.com/me/app.git"]);
        let parent = parse_github_remote_url("https://github.com/acme/app.git").unwrap();
        let head_of = |remote: Option<&str>| {
            let action = PrAction::Create {
                title: "t".into(),
                body: String::new(),
                base: "main".into(),
                draft: false,
                override_preflight: false,
                override_reason: None,
                head: Some("feat/b".into()),
                head_remote: remote.map(Into::into),
                reviewers: Vec::new(),
                labels: Vec::new(),
                assignees: Vec::new(),
            };
            resolve_create_head(&root, &parent, &action).map(|(named, _)| match named {
                PrAction::Create { head, .. } => head.unwrap_or_default(),
                other => panic!("{other:?}"),
            })
        };
        let head_on = |remote: &str| head_of(Some(remote));
        git(&[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ]);
        // The remote an unpublished branch goes to here is the parent, so the
        // branch is not looked for on the fork.
        git(&["commit", "--allow-empty", "-q", "-m", "base"]);
        git(&["branch", "feat/b"]);
        git(&["config", "checkout.defaultRemote", "upstream"]);
        let to = crate::engine::git_writer::GitWriter::push_destination(&root, "feat/b").unwrap();
        assert_eq!(to.remote, "upstream");
        assert_eq!(head_on(&to.remote).unwrap(), "feat/b");
        assert_eq!(head_on("origin").unwrap(), "me:feat/b");
        assert!(head_on("gone").is_err());

        // Not on GitHub, or another repository of the parent's owner.
        for url in [
            "https://gitlab.com/me/app.git",
            "https://github.com/acme/other.git",
        ] {
            git(&["remote", "set-url", "origin", url]);
            let refused = head_on("origin").unwrap_err();
            assert!(refused.contains("cannot be opened from"), "{refused:?}");
        }

        // One remote, fetched from the parent and pushed to the fork.
        git(&["remote", "remove", "origin"]);
        git(&[
            "remote",
            "set-url",
            "--push",
            "upstream",
            "https://github.com/me/app.git",
        ]);
        assert_eq!(head_on("upstream").unwrap(), "me:feat/b");

        // The same when nothing says where it was pushed, as on a second try.
        assert_eq!(head_of(None).unwrap(), "me:feat/b");
        git(&["config", "branch.feat/b.remote", "upstream"]);
        git(&["remote", "add", "other", "https://github.com/them/app.git"]);
        assert_eq!(head_of(None).unwrap(), "me:feat/b", "one of two remotes");
        let push_to = |url: &str| git(&["remote", "set-url", "--push", "upstream", url]);
        // The repository it fetches from in another form, or no GitHub
        // repository: the push URL says nothing new.
        for url in [
            "git@github.com:Acme/app.git",
            "https://gitlab.com/me/app.git",
        ] {
            push_to(url);
            assert_eq!(head_of(None).unwrap(), "feat/b", "{url}");
        }
        // `--head` has no name for a branch of the owner's other repository.
        push_to("https://github.com/acme/other.git");
        let refused = head_of(None).unwrap_err();
        assert!(refused.contains("cannot be opened from"), "{refused:?}");
    }
}
