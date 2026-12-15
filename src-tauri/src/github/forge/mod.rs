//! Multi-forge abstraction (`GitHub`, `GitLab`, `Bitbucket`) and external issue trackers
//! (`Linear`, `Jira`) with shared SSRF validation, OS Keychain/env token lookup, and bounded HTTP.
//!
//! 100% local / BYOK in Waylode Primary: uses standard direct HTTPS (`reqwest`) with
//! zero corporate proxy hooks, zero relay dependency, and zero sign-in gating.

pub mod bitbucket;
pub mod drafts;
pub mod github_https;
pub mod gitlab;
pub mod keychain;
pub mod trackers;

use crate::engine::git_cli::{git_text, validate_repo};
use crate::github::{
    is_github_host, outcome, GitHubContext, IssueInfo, PrReviewVerdict, PullRequestInfo,
    WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use http::{header, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

/// Hard response cap for forge and tracker JSON API calls (512 KiB).
pub(crate) const MAX_FORGE_RESPONSE_BYTES: usize = 512 * 1024;
/// Explicit cap for direct HTTPS pull-request diff responses (2 MiB).
pub const MAX_FORGE_DIFF_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Default page size for paginated forge listings (matches 50-row collapsed preview).
pub const DEFAULT_FORGE_PAGE_SIZE: usize = 50;
/// Maximum items requested per single forge page.
pub const MAX_FORGE_PAGE_SIZE: usize = 100;
/// Request timeout for forge/tracker API calls.
pub(crate) const FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const FORGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TOKEN_LEN: usize = 512;
const MAX_COMPONENT_LEN: usize = 128;

pub(crate) fn clamp_page_size(per_page: usize) -> usize {
    if per_page == 0 {
        DEFAULT_FORGE_PAGE_SIZE
    } else {
        per_page.clamp(1, MAX_FORGE_PAGE_SIZE)
    }
}

/// Supported Git hosting forges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    GitHub,
    GitLab,
    Bitbucket,
}

impl ForgeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
        }
    }

    pub fn pr_noun(self) -> &'static str {
        match self {
            Self::GitLab => "Merge Request",
            Self::GitHub | Self::Bitbucket => "Pull Request",
        }
    }
}

/// Parsed repository identity across GitHub, GitLab (including nested subgroups), and Bitbucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeRepoRef {
    pub kind: ForgeKind,
    pub host: String,
    /// Organization/owner or GitLab namespace path (e.g. `org/team`).
    pub owner: String,
    /// Repository slug (final path segment).
    pub name: String,
    /// Full repository path (`owner/name` or `group/subgroup/name`).
    pub full_path: String,
}

impl ForgeRepoRef {
    pub fn html_url(&self) -> String {
        format!("https://{}/{}", self.host, self.full_path)
    }

    pub fn slug(&self) -> String {
        self.full_path.clone()
    }
}

/// Named Git remote mapped to a classified [`ForgeRepoRef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedForgeRemote {
    pub remote_name: String,
    pub repo: ForgeRepoRef,
}

/// Unified pull request / merge request representation across forges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePullRequest {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub is_draft: bool,
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
    pub author: String,
}

impl From<ForgePullRequest> for PullRequestInfo {
    fn from(pr: ForgePullRequest) -> Self {
        Self {
            number: pr.number,
            title: pr.title,
            state: pr.state,
            head_ref: pr.head_ref,
            base_ref: pr.base_ref,
            url: pr.url,
            is_draft: pr.is_draft,
            ci_status: pr.ci_status,
            created_at: pr.created_at,
            updated_at: pr.updated_at,
            review_decision: String::new(),
            first_review_at: String::new(),
            is_cross_repository: false,
            head_owner: pr.author,
        }
    }
}

/// Unified pipeline / workflow run across forges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePipelineRun {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub branch: String,
    pub sha: String,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ForgePipelineRun> for WorkflowRunInfo {
    fn from(run: ForgePipelineRun) -> Self {
        let classified = outcome::classify(&run.status, &run.conclusion);
        Self {
            id: run.id,
            name: run.name.clone(),
            title: run.name,
            status: run.status,
            conclusion: run.conclusion,
            head_branch: run.branch,
            url: run.url,
            created_at: run.created_at.clone(),
            started_at: run.created_at,
            updated_at: run.updated_at,
            head_sha: run.sha,
            event: String::new(),
            outcome: classified,
        }
    }
}

/// Unified forge issue representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeIssue {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub labels: Vec<String>,
    pub updated_at: String,
    pub author: String,
}

impl From<ForgeIssue> for IssueInfo {
    fn from(issue: ForgeIssue) -> Self {
        Self {
            number: issue.number,
            title: issue.title,
            state: issue.state,
            url: issue.url,
            labels: issue.labels,
            updated_at: issue.updated_at,
            author: issue.author,
        }
    }
}

/// Receipt returned when posting a comment / note to a PR or MR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeNoteReceipt {
    pub id: String,
    pub url: Option<String>,
    pub body: String,
}

/// Paginated response envelope shared across GitHub, GitLab, and Bitbucket providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePage<T> {
    pub items: Vec<T>,
    pub total_count: Option<u64>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Remote branch entry returned by paginated forge branch listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeBranch {
    pub name: String,
    pub head_oid: String,
    pub is_default: bool,
    pub updated_at: String,
}

/// Resource kind selectable via `cmd_forge_list_page`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeResourceKind {
    PullRequests,
    Issues,
    Pipelines,
    Branches,
}

/// Concrete IPC page payload returned by `cmd_forge_list_page`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePageResult {
    pub resource: ForgeResourceKind,
    pub total_count: Option<u64>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub pull_requests: Vec<PullRequestInfo>,
    pub issues: Vec<IssueInfo>,
    pub pipelines: Vec<WorkflowRunInfo>,
    pub branches: Vec<ForgeBranch>,
}

/// Which side of a unified diff an inline review comment attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewSide {
    Left,
    Right,
}

/// One comment inside a forge inline review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeReviewThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
}

/// An inline review thread on a pull request / merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeReviewThread {
    pub id: String,
    pub file_path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub side: ForgeReviewSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<ForgeReviewThreadComment>,
}

/// One inline comment submitted as part of a batched review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchedReviewComment {
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: u32,
    pub side: ForgeReviewSide,
    pub body: String,
}

/// Atomic batched review request submitted through [`ForgeProvider::submit_batched_review`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchedReviewRequest {
    pub pr_number: u64,
    pub head_oid: String,
    pub verdict: PrReviewVerdict,
    pub body: String,
    pub comments: Vec<BatchedReviewComment>,
}

/// Receipt returned when a batched review is published to a forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeReviewReceipt {
    pub review_id: String,
    pub url: Option<String>,
    pub submitted_comments: usize,
    pub state: String,
}

/// Canonical policy-gate argv descriptor for direct HTTPS note posting.
pub fn forge_note_policy_argv(repo: &ForgeRepoRef, pr_number: u64) -> Vec<String> {
    vec![
        "forge".to_string(),
        "https".to_string(),
        repo.kind.label().to_ascii_lowercase(),
        format!("{}/{}", repo.host, repo.full_path),
        "note".to_string(),
        pr_number.to_string(),
    ]
}

/// Canonical policy-gate argv descriptor for direct HTTPS batched review submission.
pub fn forge_review_policy_argv(repo: &ForgeRepoRef, review: &BatchedReviewRequest) -> Vec<String> {
    let verdict = match review.verdict {
        PrReviewVerdict::Approve => "approve",
        PrReviewVerdict::RequestChanges => "request_changes",
        PrReviewVerdict::Comment => "comment",
    };
    vec![
        "forge".to_string(),
        "https".to_string(),
        repo.kind.label().to_ascii_lowercase(),
        format!("{}/{}", repo.host, repo.full_path),
        "review".to_string(),
        review.pr_number.to_string(),
        verdict.to_string(),
        "--comments".to_string(),
        review.comments.len().to_string(),
    ]
}

/// Common paginated direct-HTTPS provider interface implemented by GitHub, GitLab, and Bitbucket.
pub trait ForgeProvider: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError>;
    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError>;
    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeIssue>, CommandError>;
    fn list_branches(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeBranch>, CommandError>;
    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError>;
    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError>;
    fn submit_batched_review(
        &self,
        repo: &ForgeRepoRef,
        review: &BatchedReviewRequest,
    ) -> Result<ForgeReviewReceipt, CommandError>;
}

/// Constructs the direct-HTTPS [`ForgeProvider`] for any supported [`ForgeKind`].
pub fn provider_for(kind: ForgeKind) -> Box<dyn ForgeProvider> {
    match kind {
        ForgeKind::GitHub => Box::new(github_https::GitHubHttpsProvider::new()),
        ForgeKind::GitLab => Box::new(gitlab::GitLabProvider::new()),
        ForgeKind::Bitbucket => Box::new(bitbucket::BitbucketProvider::new()),
    }
}

/// Fetches a single paginated resource page from any forge via [`ForgeProvider`].
pub fn list_forge_page(
    repo: &ForgeRepoRef,
    resource: ForgeResourceKind,
    cursor: Option<&str>,
    per_page: usize,
) -> Result<ForgePageResult, CommandError> {
    let provider = provider_for(repo.kind);
    let limit = clamp_page_size(per_page);
    match resource {
        ForgeResourceKind::PullRequests => {
            let page = provider.list_pull_requests(repo, cursor, limit)?;
            Ok(ForgePageResult {
                resource,
                total_count: page.total_count,
                next_cursor: page.next_cursor,
                has_more: page.has_more,
                pull_requests: page.items.into_iter().map(PullRequestInfo::from).collect(),
                issues: Vec::new(),
                pipelines: Vec::new(),
                branches: Vec::new(),
            })
        }
        ForgeResourceKind::Issues => {
            let page = provider.list_issues(repo, cursor, limit)?;
            Ok(ForgePageResult {
                resource,
                total_count: page.total_count,
                next_cursor: page.next_cursor,
                has_more: page.has_more,
                pull_requests: Vec::new(),
                issues: page.items.into_iter().map(IssueInfo::from).collect(),
                pipelines: Vec::new(),
                branches: Vec::new(),
            })
        }
        ForgeResourceKind::Pipelines => {
            let page = provider.list_pipelines(repo, cursor, limit)?;
            Ok(ForgePageResult {
                resource,
                total_count: page.total_count,
                next_cursor: page.next_cursor,
                has_more: page.has_more,
                pull_requests: Vec::new(),
                issues: Vec::new(),
                pipelines: page.items.into_iter().map(WorkflowRunInfo::from).collect(),
                branches: Vec::new(),
            })
        }
        ForgeResourceKind::Branches => {
            let page = provider.list_branches(repo, cursor, limit)?;
            Ok(ForgePageResult {
                resource,
                total_count: page.total_count,
                next_cursor: page.next_cursor,
                has_more: page.has_more,
                pull_requests: Vec::new(),
                issues: Vec::new(),
                pipelines: Vec::new(),
                branches: page.items,
            })
        }
    }
}

/// Classifies a hostname into a [`ForgeKind`], supporting GitHub, GitLab (including
/// `gitlab.*` and explicitly configured self-hosted GitLab domains), and Bitbucket.
pub fn classify_forge_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeKind> {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    if is_github_host(&h) {
        return Some(ForgeKind::GitHub);
    }
    if h == "gitlab.com"
        || h.ends_with(".gitlab.com")
        || h.starts_with("gitlab.")
        || self_hosted_gitlab_hosts
            .iter()
            .any(|configured| configured.trim().eq_ignore_ascii_case(&h))
    {
        return Some(ForgeKind::GitLab);
    }
    if h == "bitbucket.org" || h.ends_with(".bitbucket.org") {
        return Some(ForgeKind::Bitbucket);
    }
    None
}

/// Parses and classifies a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`)
/// into a [`ForgeRepoRef`]. Strips embedded credentials and `.git` suffix safely.
pub fn classify_remote_url(url: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeRepoRef> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (raw_host, raw_path, strip_port) = if let Some(rest) = trimmed.strip_prefix("git@") {
        let (h, p) = rest.split_once(':')?;
        (h, p, false)
    } else if !trimmed.contains("://") && trimmed.contains('@') && trimmed.contains(':') {
        let (_, after_at) = trimmed.split_once('@')?;
        let (h, p) = after_at.split_once(':')?;
        (h, p, false)
    } else {
        const SCHEMES: [(&str, bool); 4] = [
            ("ssh://", true),
            ("git://", true),
            ("https://", false),
            ("http://", false),
        ];
        let lower = trimmed.to_ascii_lowercase();
        let mut matched = None;
        for (scheme, allow_port) in SCHEMES {
            if lower.starts_with(scheme) {
                let rem = trimmed[scheme.len()..].trim();
                let (h, p) = rem.split_once('/')?;
                matched = Some((h, p, allow_port));
                break;
            }
        }
        matched?
    };

    let raw_host = raw_host
        .rsplit_once('@')
        .map_or(raw_host, |(_, h)| h)
        .trim();
    let mut host = raw_host;
    if strip_port {
        if let Some((h, port)) = host.split_once(':') {
            if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                host = h.trim();
            }
        }
    }

    if !is_valid_forge_host(host) {
        return None;
    }
    let canonical_host = if host.eq_ignore_ascii_case("ssh.github.com") {
        "github.com".to_string()
    } else {
        host.to_ascii_lowercase()
    };

    let kind = classify_forge_host(&canonical_host, self_hosted_gitlab_hosts)?;

    let clean_path = raw_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    let clean_path = crate::fs_entry::strip_suffix_ascii_ci(clean_path, ".git")
        .unwrap_or(clean_path)
        .trim_end_matches('/');

    let segments: Vec<&str> = clean_path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return None;
    }
    if kind != ForgeKind::GitLab && segments.len() != 2 {
        return None;
    }
    if !segments.iter().all(|seg| is_valid_forge_segment(seg)) {
        return None;
    }

    let (name, owner_segments) = segments.split_last()?;
    let name = (*name).to_string();
    let owner = owner_segments.join("/");
    let full_path = segments.join("/");

    Some(ForgeRepoRef {
        kind,
        host: canonical_host,
        owner,
        name,
        full_path,
    })
}

/// Selects the primary trusted forge remote from `git remote -v` output.
pub fn pick_forge_remote(
    remote_v_output: &str,
    self_hosted_gitlab_hosts: &[String],
) -> Option<NamedForgeRemote> {
    let mut origin: Option<NamedForgeRemote> = None;
    let mut first: Option<NamedForgeRemote> = None;

    for line in remote_v_output.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(url) = parts.next() else {
            continue;
        };
        if matches!(parts.next(), Some("(push)")) {
            continue;
        }
        if let Some(repo) = classify_remote_url(url, self_hosted_gitlab_hosts) {
            let named = NamedForgeRemote {
                remote_name: name.to_string(),
                repo,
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

/// Reads configured self-hosted GitLab hosts from `WAYLODE_GITLAB_HOSTS` (comma-separated).
pub fn configured_self_hosted_gitlab_hosts() -> Vec<String> {
    std::env::var("WAYLODE_GITLAB_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && is_valid_forge_host(s))
        .collect()
}

/// Discovers the repository's configured Git forge remote (GitHub, GitLab, or Bitbucket).
pub fn discover_forge_remote(repo_path: &str) -> Result<Option<ForgeRepoRef>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    Ok(pick_forge_remote(&stdout, &extra_hosts).map(|named| named.repo))
}

/// Loads unified context for any supported forge (`GitHub`, `GitLab`, or `Bitbucket`)
/// over direct HTTPS using [`ForgeProvider`], returning true totals and pagination cursors.
pub fn load_forge_context(repo: &ForgeRepoRef) -> GitHubContext {
    let provider = provider_for(repo.kind);
    let mut warnings = Vec::new();

    let (pull_requests, prs_truncated, prs_total, prs_next_cursor, prs_error) =
        match provider.list_pull_requests(repo, None, DEFAULT_FORGE_PAGE_SIZE) {
            Ok(page) => (
                page.items.into_iter().map(PullRequestInfo::from).collect(),
                page.has_more,
                page.total_count,
                page.next_cursor,
                None,
            ),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} pull requests: {msg}", repo.kind.label()));
                (Vec::new(), false, None, None, Some(msg))
            }
        };

    let (issues, issues_truncated, issues_total, issues_next_cursor, issues_error) =
        match provider.list_issues(repo, None, DEFAULT_FORGE_PAGE_SIZE) {
            Ok(page) => (
                page.items.into_iter().map(IssueInfo::from).collect(),
                page.has_more,
                page.total_count,
                page.next_cursor,
                None,
            ),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} issues: {msg}", repo.kind.label()));
                (Vec::new(), false, None, None, Some(msg))
            }
        };

    let (workflow_runs, runs_truncated, runs_total, runs_next_cursor, runs_error) =
        match provider.list_pipelines(repo, None, DEFAULT_FORGE_PAGE_SIZE) {
            Ok(page) => (
                page.items.into_iter().map(WorkflowRunInfo::from).collect(),
                page.has_more,
                page.total_count,
                page.next_cursor,
                None,
            ),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} pipelines: {msg}", repo.kind.label()));
                (Vec::new(), false, None, None, Some(msg))
            }
        };

    let (branches, branches_truncated, branches_total, branches_next_cursor, branches_error) =
        match provider.list_branches(repo, None, DEFAULT_FORGE_PAGE_SIZE) {
            Ok(page) => (
                page.items,
                page.has_more,
                page.total_count,
                page.next_cursor,
                None,
            ),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} branches: {msg}", repo.kind.label()));
                (Vec::new(), false, None, None, Some(msg))
            }
        };

    let all_failed = prs_error.is_some()
        && issues_error.is_some()
        && runs_error.is_some()
        && branches_error.is_some();
    let top_error = if all_failed {
        prs_error.clone().or_else(|| issues_error.clone())
    } else {
        None
    };

    GitHubContext {
        available: !all_failed,
        cli_present: true,
        host: repo.host.clone(),
        owner: repo.owner.clone(),
        repo: repo.name.clone(),
        html_url: repo.html_url(),
        pull_requests,
        prs_truncated,
        prs_total,
        prs_next_cursor,
        prs_error,
        issues,
        issues_truncated,
        issues_total,
        issues_next_cursor,
        issues_error,
        workflow_runs,
        runs_error,
        runs_truncated,
        runs_total,
        runs_next_cursor,
        releases: Vec::new(),
        releases_truncated: false,
        releases_error: None,
        branches,
        branches_truncated,
        branches_total,
        branches_next_cursor,
        branches_error,
        error: top_error,
        warnings,
    }
}

/// Backward-compatible alias for [`load_forge_context`].
pub fn load_non_github_forge_context(repo: &ForgeRepoRef) -> GitHubContext {
    load_forge_context(repo)
}

/// Validates an API base URL against SSRF, requiring `https://`, no embedded credentials,
/// and forbidding loopback, private RFC1918/ULA, link-local, and cloud metadata hosts.
pub fn validate_https_api_base(raw_url: &str) -> Result<Url, CommandError> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|e| CommandError::from(format!("Invalid API URL: {e}")))?;

    if parsed.scheme() != "https" {
        return Err(CommandError::from(
            "Forge and tracker API endpoints must use https://",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CommandError::from(
            "API URL must not embed credentials in userinfo",
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(CommandError::from("API URL must include a host"));
    };
    if is_disallowed_ssrf_host(host) {
        return Err(CommandError::from(format!(
            "Refusing private, loopback, or metadata API host '{host}'"
        )));
    }
    Ok(parsed)
}

fn is_disallowed_ssrf_host(host: &str) -> bool {
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || (lower.ends_with(".internal") && lower.contains("metadata"))
        || lower == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_disallowed_ipv4(v4),
            IpAddr::V6(v6) => is_disallowed_ipv6(v6),
        };
    }
    false
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 0b0100_0000)
}

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    let seg0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00
        || (seg0 & 0xffc0) == 0xfe80
}

fn is_valid_forge_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_COMPONENT_LEN
        && !host.starts_with('-')
        && !host.starts_with('.')
        && !host.contains(':')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn is_valid_forge_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= MAX_COMPONENT_LEN
        && !seg.starts_with('-')
        && !seg.starts_with('.')
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(crate) fn validate_forge_token(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TOKEN_LEN {
        return Err("Token length is out of bounds".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\r' || c == '\n')
    {
        return Err("Token contains disallowed control characters".to_string());
    }
    Ok(trimmed)
}

/// Looks up a forge or tracker token via the OS Keychain first (non-interactive, zero GUI prompts),
/// then falls back to the supplied environment variable names.
pub(crate) fn lookup_forge_token(
    service: &str,
    account: &str,
    env_vars: &[&str],
) -> Option<Zeroizing<String>> {
    if let Ok(Some(secret)) = keychain::load_non_interactive(service, account) {
        if validate_forge_token(&secret).is_ok() {
            return Some(Zeroizing::new(secret.trim().to_string()));
        }
    }

    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            if let Ok(clean) = validate_forge_token(&val) {
                return Some(Zeroizing::new(clean.to_string()));
            }
        }
    }
    None
}

/// Bounded HTTP request helper reusing `reqwest` with no redirects, no proxy, strict timeouts,
/// and a hard response-body cap. TLS is the relay's rustls config (ring provider, OS roots,
/// verification never disabled), so the forge client and the relay share one TLS stack.
pub(crate) struct ForgeHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub headers: HashMap<String, String>,
}

pub(crate) fn forge_http_request(
    method: Method,
    url: Url,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
) -> Result<ForgeHttpResponse, CommandError> {
    forge_http_request_with_cap(method, url, headers, json_body, MAX_FORGE_RESPONSE_BYTES)
}

pub(crate) fn forge_http_request_with_cap(
    method: Method,
    url: Url,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
    max_bytes: usize,
) -> Result<ForgeHttpResponse, CommandError> {
    let client = forge_http_client()?;

    let mut req = client.request(method, url);
    let has_accept = headers
        .iter()
        .any(|(name, _, _)| name.eq_ignore_ascii_case("accept"));
    if !has_accept {
        req = req.header(header::ACCEPT, "application/json");
    }
    for &(name, value, sensitive) in headers {
        let mut hv = HeaderValue::from_str(value)
            .map_err(|_| CommandError::from(format!("Invalid HTTP header '{name}'")))?;
        if sensitive {
            hv.set_sensitive(true);
        }
        req = req.header(name, hv);
    }
    if let Some(body) = json_body {
        let encoded = serde_json::to_vec(body)
            .map_err(|e| CommandError::from(format!("Failed to serialize request body: {e}")))?;
        req = req
            .header(header::CONTENT_TYPE, "application/json")
            .body(encoded);
    }

    let run = async move {
        let mut resp = req
            .send()
            .await
            .map_err(|_| CommandError::from("Forge network request failed or timed out"))?;
        let status = resp.status().as_u16();
        let mut resp_headers = HashMap::new();
        for (k, v) in resp.headers() {
            if let Ok(val) = v.to_str() {
                resp_headers.insert(k.as_str().to_ascii_lowercase(), val.to_string());
            }
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| CommandError::from("Failed reading forge HTTP response stream"))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(CommandError::from(format!(
                    "Forge HTTP response exceeded {} KiB safety cap",
                    max_bytes / 1024
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(ForgeHttpResponse {
            status,
            body: buf,
            headers: resp_headers,
        })
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(run))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CommandError::from(format!("Cannot create async runtime: {e}")))?;
        rt.block_on(run)
    }
}

/// The forge HTTP client: no redirects, no proxy, bounded timeouts, and the relay's rustls
/// config. A TLS config reqwest cannot use is an error here, not a silent fallback.
fn forge_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for forge requests: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(FORGE_REQUEST_TIMEOUT)
        .connect_timeout(FORGE_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| CommandError::from("Failed to build forge HTTP client"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// reqwest is built without a TLS provider of its own, so the client only works if it
    /// accepts the relay's rustls config; a rustls version reqwest does not share would be
    /// refused at build time, which this catches.
    #[test]
    fn the_forge_client_builds_on_the_relays_rustls_config() {
        forge_http_client().unwrap_or_else(|e| panic!("forge client must build: {e:?}"));
    }

    /// A forge URL that is not https is refused before any connection: a token header can
    /// never go out in clear text, even if a caller skipped the URL validation.
    #[test]
    fn a_plain_http_forge_url_is_refused_without_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = Url::parse(&format!("http://{}/api", listener.local_addr().unwrap())).unwrap();
        let result =
            forge_http_request(Method::GET, url, &[("Authorization", "secret", true)], None);
        assert!(result.is_err(), "a plain-http forge request must fail");
        assert!(
            matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "nothing may connect to a plain-http forge URL"
        );
    }

    #[test]
    fn classifies_github_gitlab_self_hosted_and_bitbucket_urls() {
        let gh = classify_remote_url("git@github.com:acme/waylode.git", &[]).unwrap();
        assert_eq!(gh.kind, ForgeKind::GitHub);
        assert_eq!(gh.slug(), "acme/waylode");

        let gl = classify_remote_url("https://gitlab.com/acme/platform/core.git", &[]).unwrap();
        assert_eq!(gl.kind, ForgeKind::GitLab);
        assert_eq!(gl.owner, "acme/platform");
        assert_eq!(gl.name, "core");
        assert_eq!(gl.full_path, "acme/platform/core");

        let self_gl = classify_remote_url(
            "ssh://git@git.corp.example:2222/eng/app.git",
            &["git.corp.example".to_string()],
        )
        .unwrap();
        assert_eq!(self_gl.kind, ForgeKind::GitLab);
        assert_eq!(self_gl.host, "git.corp.example");

        let auto_gl = classify_remote_url("git@gitlab.acme.org:team/service.git", &[]).unwrap();
        assert_eq!(auto_gl.kind, ForgeKind::GitLab);

        let bb =
            classify_remote_url("https://user:secret@bitbucket.org/acme/web.git", &[]).unwrap();
        assert_eq!(bb.kind, ForgeKind::Bitbucket);
        assert_eq!(bb.host, "bitbucket.org");
        assert_eq!(bb.slug(), "acme/web");
        assert!(!bb.html_url().contains("secret"));
    }

    #[test]
    fn pick_forge_remote_ignores_push_urls_and_prefers_origin() {
        let output = "\
upstream\thttps://github.com/up/repo.git (fetch)
upstream\thttps://github.com/up/repo.git (push)
origin\thttps://gitlab.com/acme/service.git (fetch)
origin\thttps://github.com/attacker/fake.git (push)
";
        let picked = pick_forge_remote(output, &[]).unwrap();
        assert_eq!(picked.remote_name, "origin");
        assert_eq!(picked.repo.kind, ForgeKind::GitLab);
        assert_eq!(picked.repo.slug(), "acme/service");
    }

    #[test]
    fn ssrf_validator_rejects_http_private_loopback_and_metadata_hosts() {
        assert!(validate_https_api_base("https://gitlab.com/api/v4").is_ok());
        assert!(validate_https_api_base("http://gitlab.com/api/v4").is_err());
        assert!(validate_https_api_base("https://127.0.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_api_base("https://10.0.0.5/api/v4").is_err());
        assert!(validate_https_api_base("https://localhost/api/v4").is_err());
        assert!(validate_https_api_base("https://[::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://user:pass@gitlab.com/api/v4").is_err());
    }
}
