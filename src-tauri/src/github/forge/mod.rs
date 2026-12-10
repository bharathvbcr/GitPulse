//! Multi-forge abstraction (`GitHub`, `GitLab`, `Bitbucket`) and external issue trackers
//! (`Linear`, `Jira`) with shared SSRF validation, OS Keychain/env token lookup, and bounded HTTP.
//!
//! 100% local / BYOK in Waylode Primary: uses standard direct HTTPS (`reqwest`) with
//! zero corporate proxy hooks, zero relay dependency, and zero sign-in gating.

pub mod bitbucket;
pub mod gitlab;
pub mod keychain;
pub mod trackers;

use crate::engine::git_cli::{git_text, validate_repo};
use crate::github::{
    is_github_host, outcome, GitHubContext, GitHubSectionPage, IssueInfo, PaginatedList,
    PullRequestInfo, WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use http::{header, HeaderMap, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

/// Hard response cap for forge and tracker JSON API calls (512 KiB).
pub(crate) const MAX_FORGE_RESPONSE_BYTES: usize = 512 * 1024;
/// Request timeout for forge/tracker API calls.
pub(crate) const FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const FORGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TOKEN_LEN: usize = 512;
const MAX_COMPONENT_LEN: usize = 128;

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

/// Common provider interface implemented by GitLab and Bitbucket (and extensible to GitHub).
pub trait ForgeProvider: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<PaginatedList<ForgePullRequest>, CommandError>;
    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<PaginatedList<ForgePipelineRun>, CommandError>;
    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<PaginatedList<ForgeIssue>, CommandError>;
    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError>;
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

/// Loads unified context for a non-GitHub forge (`GitLab` or `Bitbucket`) using [`ForgeProvider`].
pub fn load_non_github_forge_context(repo: &ForgeRepoRef) -> GitHubContext {
    let provider: Box<dyn ForgeProvider> = match repo.kind {
        ForgeKind::GitLab => Box::new(gitlab::GitLabProvider::new()),
        ForgeKind::Bitbucket => Box::new(bitbucket::BitbucketProvider::new()),
        ForgeKind::GitHub => {
            return GitHubContext {
                available: false,
                cli_present: false,
                host: repo.host.clone(),
                owner: repo.owner.clone(),
                repo: repo.name.clone(),
                html_url: repo.html_url(),
                pull_requests: Vec::new(),
                prs_truncated: false,
                prs_total_count: None,
                prs_next_cursor: None,
                prs_error: None,
                issues: Vec::new(),
                issues_truncated: false,
                issues_total_count: None,
                issues_next_cursor: None,
                issues_error: None,
                workflow_runs: Vec::new(),
                runs_error: None,
                runs_truncated: false,
                runs_total_count: None,
                runs_next_cursor: None,
                releases: Vec::new(),
                releases_truncated: false,
                releases_total_count: None,
                releases_next_cursor: None,
                releases_error: None,
                error: Some("Use GitHub provider for GitHub remotes".to_string()),
                warnings: Vec::new(),
            };
        }
    };

    load_forge_context_with_provider(provider.as_ref(), repo)
}

/// Runs `list_pull_requests`, `list_issues`, and `list_pipelines` concurrently
/// with `std::thread::scope` and propagates real pagination metadata.
pub(crate) fn load_forge_context_with_provider(
    provider: &dyn ForgeProvider,
    repo: &ForgeRepoRef,
) -> GitHubContext {
    let (pr_res, issue_res, run_res) = std::thread::scope(|s| {
        let pr_handle = s.spawn(|| provider.list_pull_requests(repo, None));
        let issue_handle = s.spawn(|| provider.list_issues(repo, None));
        let run_handle = s.spawn(|| provider.list_pipelines(repo, None));
        (
            pr_handle
                .join()
                .unwrap_or_else(|_| Err(CommandError::from("Forge PR thread panicked"))),
            issue_handle
                .join()
                .unwrap_or_else(|_| Err(CommandError::from("Forge issue thread panicked"))),
            run_handle
                .join()
                .unwrap_or_else(|_| Err(CommandError::from("Forge pipeline thread panicked"))),
        )
    });

    let mut warnings = Vec::new();
    let (pull_requests, prs_truncated, prs_total_count, prs_next_cursor, prs_error) = match pr_res {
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
    let (issues, issues_truncated, issues_total_count, issues_next_cursor, issues_error) =
        match issue_res {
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
    let (workflow_runs, runs_truncated, runs_total_count, runs_next_cursor, runs_error) =
        match run_res {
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

    let all_failed = prs_error.is_some() && issues_error.is_some() && runs_error.is_some();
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
        prs_total_count,
        prs_next_cursor,
        prs_error,
        issues,
        issues_truncated,
        issues_total_count,
        issues_next_cursor,
        issues_error,
        workflow_runs,
        runs_error,
        runs_truncated,
        runs_total_count,
        runs_next_cursor,
        releases: Vec::new(),
        releases_truncated: false,
        releases_total_count: None,
        releases_next_cursor: None,
        releases_error: None,
        error: top_error,
        warnings,
    }
}

/// Loads one paginated section (`pull_requests`, `issues`, `workflow_runs`) from
/// GitLab or Bitbucket without re-fetching the other sections.
pub fn load_non_github_forge_section_page(
    repo: &ForgeRepoRef,
    section: &str,
    cursor: Option<&str>,
) -> Result<GitHubSectionPage, CommandError> {
    let provider: Box<dyn ForgeProvider> = match repo.kind {
        ForgeKind::GitLab => Box::new(gitlab::GitLabProvider::new()),
        ForgeKind::Bitbucket => Box::new(bitbucket::BitbucketProvider::new()),
        ForgeKind::GitHub => {
            return Err(CommandError::plain(
                "Use cmd_github_section_page for GitHub repositories.",
            ))
        }
    };
    match section {
        "pull_requests" => {
            let page = provider.list_pull_requests(repo, cursor)?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: page.items.into_iter().map(PullRequestInfo::from).collect(),
                issues: Vec::new(),
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "issues" => {
            let page = provider.list_issues(repo, cursor)?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: page.items.into_iter().map(IssueInfo::from).collect(),
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "workflow_runs" => {
            let page = provider.list_pipelines(repo, cursor)?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: Vec::new(),
                workflow_runs: page.items.into_iter().map(WorkflowRunInfo::from).collect(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        other => Err(CommandError::from(format!(
            "Unsupported forge section '{other}'"
        ))),
    }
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
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

pub(crate) fn forge_http_request(
    method: Method,
    url: Url,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
) -> Result<ForgeHttpResponse, CommandError> {
    let client = forge_http_client()?;

    let mut req = client
        .request(method, url)
        .header(header::ACCEPT, "application/json");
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
        let headers = resp.headers().clone();
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| CommandError::from("Failed reading forge HTTP response stream"))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_FORGE_RESPONSE_BYTES {
                return Err(CommandError::from(
                    "Forge HTTP response exceeded 512 KiB safety cap",
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(ForgeHttpResponse {
            status,
            headers,
            body: buf,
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

    #[test]
    fn load_forge_context_fetches_sections_in_parallel_and_propagates_pagination() {
        use std::sync::{Arc, Barrier};

        struct BarrierProvider {
            barrier: Arc<Barrier>,
        }

        impl ForgeProvider for BarrierProvider {
            fn kind(&self) -> ForgeKind {
                ForgeKind::GitLab
            }

            fn list_pull_requests(
                &self,
                _repo: &ForgeRepoRef,
                _cursor: Option<&str>,
            ) -> Result<PaginatedList<ForgePullRequest>, CommandError> {
                self.barrier.wait();
                Ok(PaginatedList {
                    items: vec![ForgePullRequest {
                        number: 1,
                        title: "MR 1".into(),
                        state: "OPEN".into(),
                        head_ref: "feat".into(),
                        base_ref: "main".into(),
                        url: "https://gitlab.com/a/b/-/merge_requests/1".into(),
                        is_draft: false,
                        ci_status: "passing".into(),
                        created_at: String::new(),
                        updated_at: String::new(),
                        author: "ada".into(),
                    }],
                    total_count: Some(80),
                    has_more: true,
                    next_cursor: Some("2".into()),
                })
            }

            fn list_pipelines(
                &self,
                _repo: &ForgeRepoRef,
                _cursor: Option<&str>,
            ) -> Result<PaginatedList<ForgePipelineRun>, CommandError> {
                self.barrier.wait();
                Ok(PaginatedList {
                    items: vec![],
                    total_count: Some(5),
                    has_more: false,
                    next_cursor: None,
                })
            }

            fn list_issues(
                &self,
                _repo: &ForgeRepoRef,
                _cursor: Option<&str>,
            ) -> Result<PaginatedList<ForgeIssue>, CommandError> {
                self.barrier.wait();
                Ok(PaginatedList {
                    items: vec![],
                    total_count: Some(120),
                    has_more: true,
                    next_cursor: Some("2".into()),
                })
            }

            fn post_note(
                &self,
                _repo: &ForgeRepoRef,
                _pr_number: u64,
                _body: &str,
            ) -> Result<ForgeNoteReceipt, CommandError> {
                unreachable!()
            }
        }

        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".into(),
            owner: "acme".into(),
            name: "app".into(),
            full_path: "acme/app".into(),
        };
        let provider = BarrierProvider {
            barrier: Arc::new(Barrier::new(3)),
        };
        let ctx = load_forge_context_with_provider(&provider, &repo);
        assert!(ctx.available);
        assert!(ctx.prs_truncated);
        assert_eq!(ctx.prs_total_count, Some(80));
        assert_eq!(ctx.prs_next_cursor.as_deref(), Some("2"));
        assert!(ctx.issues_truncated);
        assert_eq!(ctx.issues_total_count, Some(120));
        assert_eq!(ctx.issues_next_cursor.as_deref(), Some("2"));
        assert!(!ctx.runs_truncated);
        assert_eq!(ctx.runs_total_count, Some(5));
        assert_eq!(ctx.runs_next_cursor, None);
    }
}
