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
    is_github_host, outcome, GitHubContext, IssueInfo, PullRequestInfo, WorkflowRunInfo,
    BIDI_OVERRIDE_CHARS,
};
use crate::ipc_error::CommandError;
use crate::task_source::{is_private_or_loopback_v4, is_private_or_reserved_v6};
use http::{header, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

/// Hard response cap for forge and tracker JSON API calls (512 KiB).
pub(crate) const MAX_FORGE_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum byte length for outbound forge notes/comments (64 KiB, matching GitHub).
const MAX_FORGE_NOTE_BYTES: usize = 64 * 1024;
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
    ) -> Result<Vec<ForgePullRequest>, CommandError>;
    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError>;
    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError>;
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
                error: Some("Use GitHub provider for GitHub remotes".to_string()),
                warnings: Vec::new(),
            };
        }
    };

    let mut warnings = Vec::new();
    let (pull_requests, prs_error) = match provider.list_pull_requests(repo) {
        Ok(prs) => (prs.into_iter().map(PullRequestInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} pull requests: {msg}", repo.kind.label()));
            (Vec::new(), Some(msg))
        }
    };
    let (issues, issues_error) = match provider.list_issues(repo) {
        Ok(list) => (list.into_iter().map(IssueInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} issues: {msg}", repo.kind.label()));
            (Vec::new(), Some(msg))
        }
    };
    let (workflow_runs, runs_error) = match provider.list_pipelines(repo) {
        Ok(runs) => (runs.into_iter().map(WorkflowRunInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} pipelines: {msg}", repo.kind.label()));
            (Vec::new(), Some(msg))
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
        prs_truncated: false,
        prs_error,
        issues,
        issues_truncated: false,
        issues_error,
        workflow_runs,
        runs_error,
        runs_truncated: false,
        releases: Vec::new(),
        releases_truncated: false,
        releases_error: None,
        error: top_error,
        warnings,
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

/// Validates an outbound forge note/comment body: non-empty, at most 64 KiB,
/// no control characters other than markdown whitespace (`\n`, `\r`, `\t`),
/// no Unicode bidirectional overrides, and no detected secrets.
pub(crate) fn validate_forge_note_body<'a>(
    subject: &str,
    body: &'a str,
) -> Result<&'a str, CommandError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(CommandError::from(format!(
            "{subject} body cannot be empty"
        )));
    }
    if body.len() > MAX_FORGE_NOTE_BYTES {
        return Err(CommandError::from(format!(
            "{subject} body exceeds the 64 KiB limit"
        )));
    }
    if let Some(ctrl) = body
        .chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(CommandError::from(format!(
            "{subject} body must not contain control characters (found U+{:04X})",
            ctrl as u32
        )));
    }
    if let Some(bidi) = body.chars().find(|c| BIDI_OVERRIDE_CHARS.contains(c)) {
        return Err(CommandError::from(format!(
            "{subject} body must not contain the bidirectional override U+{:04X}",
            bidi as u32
        )));
    }
    if dc_redact::contains_secret(trimmed) {
        return Err(CommandError::from(format!(
            "{subject} body appears to contain a secret or credential and was blocked"
        )));
    }
    Ok(trimmed)
}

/// Builds a canonical argv representation for posting a note/comment on a
/// non-GitHub forge PR/MR so the Manvi write gate can judge the target action.
pub(crate) fn forge_post_note_argv(
    repo: &ForgeRepoRef,
    pr_number: u64,
) -> Result<Vec<String>, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from(
            "Pull/merge request number must be greater than zero",
        ));
    }
    if !is_valid_forge_host(&repo.host) {
        return Err(CommandError::from(format!(
            "Invalid forge host '{}'",
            repo.host
        )));
    }
    let repo_target = format!("{}/{}", repo.host, repo.full_path);
    match repo.kind {
        ForgeKind::GitLab => Ok(vec![
            "glab".to_string(),
            "mr".to_string(),
            "note".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo_target,
        ]),
        ForgeKind::Bitbucket => Ok(vec![
            "bitbucket".to_string(),
            "pr".to_string(),
            "comment".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo_target,
        ]),
        ForgeKind::GitHub => Err(CommandError::plain(
            "Use GitHub CLI actions for GitHub pull requests.",
        )),
    }
}

pub(crate) fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_or_loopback_v4(v4),
        IpAddr::V6(v6) => is_private_or_reserved_v6(v6),
    }
}

fn is_disallowed_ssrf_host(host: &str) -> bool {
    let lower = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower == "internal"
        || lower.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return is_disallowed_ip(ip);
    }
    false
}

pub(crate) fn is_valid_forge_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_COMPONENT_LEN
        && !host.starts_with('-')
        && !host.starts_with('.')
        && !host.contains(':')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

pub(crate) fn is_valid_forge_segment(seg: &str) -> bool {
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

/// Returns true when `host` is a canonical cloud endpoint for `service` and may
/// safely fall back to ambient process environment tokens.
pub(crate) fn is_canonical_forge_or_tracker_host(service: &str, host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    match service {
        gitlab::GITLAB_KEYCHAIN_SERVICE => lower == "gitlab.com",
        bitbucket::BITBUCKET_KEYCHAIN_SERVICE => {
            lower == "bitbucket.org" || lower == "api.bitbucket.org"
        }
        trackers::LINEAR_KEYCHAIN_SERVICE => lower == "linear" || lower == "api.linear.app",
        trackers::JIRA_KEYCHAIN_SERVICE => {
            lower.ends_with(".atlassian.net") && lower.len() > ".atlassian.net".len()
        }
        _ => false,
    }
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
/// then falls back to the supplied environment variable names **only** when the target host is a
/// canonical cloud host or an explicitly trusted/locally discovered remote.
pub(crate) fn lookup_forge_token(
    service: &str,
    account: &str,
    env_vars: &[&str],
    allow_env_for_trusted_remote: bool,
) -> Option<Zeroizing<String>> {
    if let Ok(Some(secret)) = keychain::load_non_interactive(service, account) {
        if validate_forge_token(&secret).is_ok() {
            return Some(Zeroizing::new(secret.trim().to_string()));
        }
    }

    let allow_env =
        allow_env_for_trusted_remote || is_canonical_forge_or_tracker_host(service, account);
    if !allow_env {
        return None;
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
}

pub(crate) fn forge_http_request(
    method: Method,
    url: Url,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
) -> Result<ForgeHttpResponse, CommandError> {
    let url = validate_https_api_base(url.as_str())?;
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
        Ok(ForgeHttpResponse { status, body: buf })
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

type LookupFuture = Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, std::io::Error>> + Send>>;
type LookupFn = Arc<dyn Fn(String) -> LookupFuture + Send + Sync>;

/// Custom `reqwest::dns::Resolve` that validates every resolved IP against private,
/// loopback, and reserved ranges and returns the validated addresses directly to
/// `reqwest` so the connection is pinned to those IPs (preventing DNS rebinding).
struct SsrfSafeResolver {
    lookup: LookupFn,
}

impl SsrfSafeResolver {
    fn system() -> Self {
        Self {
            lookup: Arc::new(|host: String| {
                Box::pin(async move {
                    let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
                    Ok(addrs.collect())
                })
            }),
        }
    }

    #[cfg(test)]
    fn with_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Result<Vec<SocketAddr>, std::io::Error> + Send + Sync + 'static,
    {
        let lookup = Arc::new(lookup);
        Self {
            lookup: Arc::new(move |host: String| {
                let lookup = Arc::clone(&lookup);
                Box::pin(async move { lookup(&host) })
            }),
        }
    }

    async fn resolve_and_validate(
        host: String,
        lookup: LookupFn,
    ) -> Result<Vec<SocketAddr>, std::io::Error> {
        if is_disallowed_ssrf_host(&host) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("Refusing private, loopback, or internal host '{host}'"),
            ));
        }
        let addrs = lookup(host.clone()).await?;
        if addrs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("DNS resolution returned no addresses for '{host}'"),
            ));
        }
        for addr in &addrs {
            if is_disallowed_ip(addr.ip()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "Refusing private, loopback, or reserved resolved IP {} for '{host}'",
                        addr.ip()
                    ),
                ));
            }
        }
        Ok(addrs)
    }
}

impl reqwest::dns::Resolve for SsrfSafeResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let lookup = Arc::clone(&self.lookup);
        Box::pin(async move {
            let addrs = Self::resolve_and_validate(host, lookup).await?;
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// The forge HTTP client: no redirects, no proxy, bounded timeouts, DNS-aware SSRF
/// validation with pinned resolved addresses, and the relay's rustls config.
/// A TLS config reqwest cannot use is an error here, not a silent fallback.
fn forge_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for forge requests: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .dns_resolver(Arc::new(SsrfSafeResolver::system()))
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
        // Additional reserved ranges & all `.internal` hosts
        assert!(validate_https_api_base("https://198.18.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://240.0.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://service.corp.internal/api/v4").is_err());
        assert!(validate_https_api_base("https://[64:ff9b::10.0.0.1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[2002:0a00:0001::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[::ffff:0:127.0.0.1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[2001:0000::1]/api/v4").is_err());
    }

    #[test]
    fn dns_ssrf_resolver_blocks_private_and_reserved_resolved_ips_and_pins_public_ips() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build test runtime");

        let blocked_cases: &[&str] = &[
            "127.0.0.1:0",
            "10.0.0.8:0",
            "169.254.169.254:0",
            "100.64.0.1:0",
            "198.18.0.1:0",
            "240.0.0.1:0",
            "[::1]:0",
            "[::ffff:127.0.0.1]:0",
            "[::ffff:0:10.0.0.1]:0",
            "[64:ff9b::10.0.0.1]:0",
            "[2002:0a00:0001::1]:0",
            "[2001:0000::1]:0",
        ];

        for addr_str in blocked_cases {
            let addr: SocketAddr = addr_str.parse().expect("valid test socket addr");
            let resolver = SsrfSafeResolver::with_lookup(move |_| Ok(vec![addr]));
            let res = rt.block_on(SsrfSafeResolver::resolve_and_validate(
                "rebind.example.com".to_string(),
                Arc::clone(&resolver.lookup),
            ));
            assert!(
                res.is_err(),
                "resolver must block resolved address {addr_str}"
            );
        }

        // Mixed public + private resolution must be rejected as a whole.
        let public_addr: SocketAddr = "93.184.216.34:0".parse().unwrap();
        let private_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mixed_resolver =
            SsrfSafeResolver::with_lookup(move |_| Ok(vec![public_addr, private_addr]));
        assert!(rt
            .block_on(SsrfSafeResolver::resolve_and_validate(
                "mixed.example.com".to_string(),
                Arc::clone(&mixed_resolver.lookup),
            ))
            .is_err());

        // Public IP resolution succeeds and returns the exact pinned address.
        let ok_resolver = SsrfSafeResolver::with_lookup(move |_| Ok(vec![public_addr]));
        let resolved = rt
            .block_on(SsrfSafeResolver::resolve_and_validate(
                "gitlab.example.com".to_string(),
                Arc::clone(&ok_resolver.lookup),
            ))
            .expect("public IP must resolve");
        assert_eq!(resolved, vec![public_addr]);
    }

    #[test]
    fn forge_note_validator_enforces_size_control_bidi_and_secret_rules() {
        assert_eq!(
            validate_forge_note_body("Forge note", "  LGTM!\n\tReady to merge.  ").unwrap(),
            "LGTM!\n\tReady to merge."
        );
        assert!(validate_forge_note_body("Forge note", "   ").is_err());
        assert!(validate_forge_note_body("Forge note", &"a".repeat(64 * 1024 + 1)).is_err());
        assert!(validate_forge_note_body("Forge note", "bad\u{0000}nul").is_err());
        assert!(validate_forge_note_body("Forge note", "bad\u{001b}esc").is_err());
        assert!(validate_forge_note_body("Forge note", "sneaky\u{202E}bidi").is_err());
        let fake_secret = format!("{}{}", "ghp_", "1234567890abcdefghijklmnopqrstuvwxyz");
        assert!(validate_forge_note_body("Forge note", &format!("token={fake_secret}")).is_err());
    }

    #[test]
    fn token_lookup_scopes_env_fallback_to_canonical_or_trusted_hosts() {
        let env_var = "WAYLODE_TEST_SCOPED_FORGE_TOKEN";
        std::env::set_var(env_var, "scoped-test-token-value");

        // Canonical cloud hosts allow ambient env fallback.
        let gitlab_cloud = lookup_forge_token(
            gitlab::GITLAB_KEYCHAIN_SERVICE,
            "gitlab.com",
            &[env_var],
            false,
        );
        assert_eq!(
            gitlab_cloud.as_deref().map(String::as_str),
            Some("scoped-test-token-value")
        );

        let jira_cloud = lookup_forge_token(
            trackers::JIRA_KEYCHAIN_SERVICE,
            "acme.atlassian.net",
            &[env_var],
            false,
        );
        assert_eq!(
            jira_cloud.as_deref().map(String::as_str),
            Some("scoped-test-token-value")
        );

        // Arbitrary caller-supplied hosts must NOT receive ambient env tokens.
        let attacker_gitlab = lookup_forge_token(
            gitlab::GITLAB_KEYCHAIN_SERVICE,
            "attacker.example.com",
            &[env_var],
            false,
        );
        assert!(attacker_gitlab.is_none());

        let attacker_jira = lookup_forge_token(
            trackers::JIRA_KEYCHAIN_SERVICE,
            "jira.attacker.example",
            &[env_var],
            false,
        );
        assert!(attacker_jira.is_none());

        // Locally discovered / trusted self-hosted remotes are allowed when opted in.
        let trusted_self_hosted = lookup_forge_token(
            gitlab::GITLAB_KEYCHAIN_SERVICE,
            "git.corp.example",
            &[env_var],
            true,
        );
        assert_eq!(
            trusted_self_hosted.as_deref().map(String::as_str),
            Some("scoped-test-token-value")
        );

        std::env::remove_var(env_var);
    }

    #[test]
    fn forge_post_note_argv_validates_kind_pr_number_and_host() {
        let gl = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };
        assert_eq!(
            forge_post_note_argv(&gl, 42).unwrap(),
            vec!["glab", "mr", "note", "42", "--repo", "gitlab.com/acme/app"]
        );
        assert!(forge_post_note_argv(&gl, 0).is_err());

        let bad_host = ForgeRepoRef {
            host: "gitlab.com:8443".to_string(),
            ..gl.clone()
        };
        assert!(forge_post_note_argv(&bad_host, 42).is_err());

        let gh = ForgeRepoRef {
            kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
            ..gl
        };
        assert!(forge_post_note_argv(&gh, 42).is_err());
    }
}
