//! Multi-forge abstraction (`GitHub`, `GitLab`, `Bitbucket`) and external issue trackers
//! (`Linear`, `Jira`) with shared SSRF validation, OS Keychain/env token lookup, and bounded HTTP.
//!
//! 100% local / BYOK in Waylode Primary: uses standard direct HTTPS (`reqwest`) with
//! zero corporate proxy hooks, zero relay dependency, and zero sign-in gating.

pub mod bitbucket;
pub mod github;
pub mod gitlab;
pub mod keychain;
pub mod trackers;

use crate::engine::git_cli::{git_text, git_text_network, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::github::actions::WorkflowsReport;
use crate::github::{
    is_github_host, outcome, validate_issue_payload, GitHubContext, GitHubRunsReport, IssueInfo,
    PrAction, PrMergeMethod, PullRequestDetail, PullRequestDiff, PullRequestInfo, WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use http::{header, HeaderValue, Method};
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

/// Explicit capability flags advertised by each forge provider so the UI can
/// adapt controls (review actions, draft toggle, merge methods, pipeline dispatch,
/// security alerts, avatars) without hardcoding provider names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCapabilities {
    pub pr_review: bool,
    pub draft_toggle: bool,
    pub merge_methods: Vec<PrMergeMethod>,
    pub pipeline_dispatch: bool,
    pub security_alerts: bool,
    pub avatars: bool,
}

impl ForgeCapabilities {
    pub fn github() -> Self {
        Self {
            pr_review: true,
            draft_toggle: true,
            merge_methods: vec![
                PrMergeMethod::Merge,
                PrMergeMethod::Squash,
                PrMergeMethod::Rebase,
            ],
            pipeline_dispatch: true,
            security_alerts: true,
            avatars: true,
        }
    }

    pub fn gitlab() -> Self {
        Self {
            pr_review: true,
            draft_toggle: true,
            merge_methods: vec![PrMergeMethod::Merge, PrMergeMethod::Squash],
            pipeline_dispatch: true,
            security_alerts: false,
            avatars: false,
        }
    }

    pub fn bitbucket() -> Self {
        Self {
            pr_review: true,
            draft_toggle: false,
            merge_methods: vec![
                PrMergeMethod::Merge,
                PrMergeMethod::Squash,
                PrMergeMethod::Rebase,
            ],
            pipeline_dispatch: true,
            security_alerts: false,
            avatars: false,
        }
    }
}

/// Unified provider interface implemented by GitHub, GitLab, and Bitbucket.
pub trait ForgeProvider: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn capabilities(&self) -> ForgeCapabilities;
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

    fn load_context(&self, _repo_path: &str, repo: &ForgeRepoRef) -> GitHubContext {
        load_provider_context(self, repo)
    }

    fn load_runs(&self, _repo_path: &str, repo: &ForgeRepoRef) -> GitHubRunsReport {
        load_provider_runs(self, repo)
    }

    fn load_workflows(&self, repo_path: &str, repo: &ForgeRepoRef) -> WorkflowsReport;

    fn view_pull_request(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError>;

    fn fetch_pull_request_diff(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError>;

    fn pr_action_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
    ) -> Result<Vec<String>, CommandError>;

    fn run_pr_action(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
        gate_argv: &[String],
    ) -> Result<String, CommandError>;

    fn checkout_pr_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<Vec<String>, CommandError>;

    fn checkout_pr(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<String, CommandError>;

    fn create_issue_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Vec<String>, CommandError>;

    fn create_issue(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError>;

    fn trigger_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        workflow: &str,
        git_ref: &str,
    ) -> Result<Vec<String>, CommandError>;

    fn trigger_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError>;

    fn rerun_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError>;

    fn rerun_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError>;

    fn cancel_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError>;

    fn cancel_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError>;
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

/// Discovers the repository's configured Git forge remote (GitHub, GitLab, or Bitbucket)
/// together with its Git remote name (e.g. `origin`).
pub fn discover_named_forge_remote(
    repo_path: &str,
) -> Result<Option<NamedForgeRemote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    Ok(pick_forge_remote(&stdout, &extra_hosts))
}

/// Discovers the repository's configured Git forge remote (GitHub, GitLab, or Bitbucket).
pub fn discover_forge_remote(repo_path: &str) -> Result<Option<ForgeRepoRef>, CommandError> {
    Ok(discover_named_forge_remote(repo_path)?.map(|named| named.repo))
}

/// Provider-neutral orchestrator for all forge operations across GitHub, GitLab, and Bitbucket.
pub struct ForgeService;

impl ForgeService {
    /// Instantiates the provider for a given [`ForgeKind`].
    pub fn provider_for(kind: ForgeKind) -> Box<dyn ForgeProvider> {
        match kind {
            ForgeKind::GitHub => Box::new(github::GitHubProvider::new()),
            ForgeKind::GitLab => Box::new(gitlab::GitLabProvider::new()),
            ForgeKind::Bitbucket => Box::new(bitbucket::BitbucketProvider::new()),
        }
    }

    /// Resolves the repository's forge remote and corresponding provider.
    pub fn resolve(
        repo_path: &str,
    ) -> Result<(NamedForgeRemote, Box<dyn ForgeProvider>), CommandError> {
        let named = discover_named_forge_remote(repo_path)?.ok_or_else(|| {
            CommandError::from(
                "No supported Git forge remote configured (GitHub, GitLab, or Bitbucket)",
            )
        })?;
        let provider = Self::provider_for(named.repo.kind);
        Ok((named, provider))
    }

    /// Loads unified forge context (PRs/MRs, issues, pipelines, releases, capabilities).
    pub fn load_context(repo_path: &str) -> GitHubContext {
        match discover_named_forge_remote(repo_path) {
            Ok(Some(named)) => {
                let provider = Self::provider_for(named.repo.kind);
                provider.load_context(repo_path, &named.repo)
            }
            Ok(None) => unavailable_forge_context(
                "No supported Git forge remote configured (GitHub, GitLab, or Bitbucket)".into(),
            ),
            Err(err) => unavailable_forge_context(err.into_message()),
        }
    }

    /// Loads the lightweight pipeline/workflow runs listing for live polling.
    pub fn load_runs(repo_path: &str) -> GitHubRunsReport {
        match discover_named_forge_remote(repo_path) {
            Ok(Some(named)) => {
                let provider = Self::provider_for(named.repo.kind);
                provider.load_runs(repo_path, &named.repo)
            }
            Ok(None) => GitHubRunsReport {
                available: false,
                checked: false,
                cli_present: false,
                owner: String::new(),
                repo: String::new(),
                runs: Vec::new(),
                truncated: false,
                error: Some("No supported Git forge remote configured".into()),
                went_red: Vec::new(),
            },
            Err(err) => GitHubRunsReport {
                available: false,
                checked: false,
                cli_present: false,
                owner: String::new(),
                repo: String::new(),
                runs: Vec::new(),
                truncated: false,
                error: Some(err.into_message()),
                went_red: Vec::new(),
            },
        }
    }

    /// Loads dispatchable workflows/pipelines for the repository's forge.
    pub fn load_workflows(repo_path: &str) -> WorkflowsReport {
        match discover_named_forge_remote(repo_path) {
            Ok(Some(named)) => {
                let provider = Self::provider_for(named.repo.kind);
                provider.load_workflows(repo_path, &named.repo)
            }
            Ok(None) => WorkflowsReport::unavailable(
                false,
                Some("No supported Git forge remote configured".into()),
            ),
            Err(err) => WorkflowsReport::unavailable(false, Some(err.into_message())),
        }
    }

    pub fn view_pull_request(
        repo_path: &str,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let (named, provider) = Self::resolve(repo_path)?;
        provider.view_pull_request(repo_path, &named.repo, number)
    }

    pub fn fetch_pull_request_diff(
        repo_path: &str,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let (named, provider) = Self::resolve(repo_path)?;
        provider.fetch_pull_request_diff(repo_path, &named.repo, number)
    }
}

pub(crate) fn unavailable_forge_context(error: String) -> GitHubContext {
    GitHubContext {
        available: false,
        cli_present: false,
        host: String::new(),
        owner: String::new(),
        repo: String::new(),
        html_url: String::new(),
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
        error: Some(error),
        warnings: Vec::new(),
        forge_kind: None,
        capabilities: None,
    }
}

/// Shared context assembly for REST-based [`ForgeProvider`] implementations.
pub(crate) fn load_provider_context<P: ForgeProvider + ?Sized>(
    provider: &P,
    repo: &ForgeRepoRef,
) -> GitHubContext {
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
        forge_kind: Some(provider.kind()),
        capabilities: Some(provider.capabilities()),
    }
}

/// Shared runs-report assembly for REST-based [`ForgeProvider`] implementations.
pub(crate) fn load_provider_runs<P: ForgeProvider + ?Sized>(
    provider: &P,
    repo: &ForgeRepoRef,
) -> GitHubRunsReport {
    let requested_at = std::time::Instant::now();
    let mut report = match provider.list_pipelines(repo) {
        Ok(runs) => GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: runs.into_iter().map(WorkflowRunInfo::from).collect(),
            truncated: false,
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

/// Shared validation for provider-neutral PR actions before constructing a gate argv.
pub(crate) fn validate_rest_pr_action(
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<(), CommandError> {
    match action {
        PrAction::Create {
            title, body, base, ..
        } => {
            if title.trim().is_empty() {
                return Err("Pull request title cannot be empty".into());
            }
            if body.len() > 65_536 {
                return Err("Pull request description is too long".into());
            }
            validate_ref_name(base).map_err(|e| e.wrap(|m| format!("Base branch: {m}")))?;
            let head =
                head_branch.ok_or("A pull request is opened from a branch; HEAD is detached")?;
            validate_ref_name(head).map_err(|e| e.wrap(|m| format!("Head branch: {m}")))?;
            if head == base {
                return Err(format!("The head and base branch are both {head}").into());
            }
            Ok(())
        }
        PrAction::Review {
            number,
            verdict,
            body,
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            if body.len() > 65_536 {
                return Err("Review body is too long".into());
            }
            if !matches!(verdict, crate::github::PrReviewVerdict::Approve) && body.trim().is_empty()
            {
                return Err("A review that comments or requests changes needs a body".into());
            }
            Ok(())
        }
        PrAction::Merge {
            number, head_oid, ..
        } => {
            if *number == 0 {
                return Err("Invalid pull request number".into());
            }
            if !head_oid.is_empty()
                && (!matches!(head_oid.len(), 40 | 64)
                    || !head_oid.chars().all(|c| c.is_ascii_hexdigit()))
            {
                return Err("Merge head commit SHA is malformed".into());
            }
            Ok(())
        }
    }
}

/// Shared canonical gate argv builder for REST forge PR actions.
pub(crate) fn rest_pr_action_gate_argv(
    provider_slug: &str,
    repo: &ForgeRepoRef,
    action: &PrAction,
    head_branch: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    validate_rest_pr_action(action, head_branch)?;
    let mut args = vec![
        "forge".to_string(),
        provider_slug.to_string(),
        "pr".to_string(),
    ];
    match action {
        PrAction::Create { base, draft, .. } => {
            args.extend([
                "create".to_string(),
                "--base".to_string(),
                base.clone(),
                "--head".to_string(),
                head_branch.unwrap_or_default().to_string(),
            ]);
            if *draft {
                args.push("--draft".to_string());
            }
        }
        PrAction::Review {
            number, verdict, ..
        } => {
            let v = match verdict {
                crate::github::PrReviewVerdict::Approve => "approve",
                crate::github::PrReviewVerdict::RequestChanges => "request-changes",
                crate::github::PrReviewVerdict::Comment => "comment",
            };
            args.extend(["review".to_string(), number.to_string(), v.to_string()]);
        }
        PrAction::Merge {
            number,
            method,
            delete_branch,
            ..
        } => {
            let m = match method {
                PrMergeMethod::Merge => "merge",
                PrMergeMethod::Squash => "squash",
                PrMergeMethod::Rebase => "rebase",
            };
            args.extend(["merge".to_string(), number.to_string(), m.to_string()]);
            if *delete_branch {
                args.push("--delete-branch".to_string());
            }
        }
    }
    args.extend(["--repo".to_string(), repo.slug()]);
    Ok(args)
}

/// Shared canonical gate argv builder for REST forge issue creation.
pub(crate) fn rest_create_issue_gate_argv(
    provider_slug: &str,
    repo: &ForgeRepoRef,
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<Vec<String>, CommandError> {
    validate_issue_payload(title, body, labels)?;
    Ok(vec![
        "forge".to_string(),
        provider_slug.to_string(),
        "issue".to_string(),
        "create".to_string(),
        "--repo".to_string(),
        repo.slug(),
    ])
}

/// Checks out a PR/MR in place via `git fetch --no-tags -- <remote> <refspec>` +
/// `git checkout -B pr/<number> FETCH_HEAD`. Used by GitLab and Bitbucket providers.
pub(crate) fn checkout_pr_via_git(
    repo_path: &str,
    remote_name: &str,
    fetch_refspec: &str,
    number: u64,
) -> Result<String, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    if remote_name.is_empty() || remote_name.starts_with('-') {
        return Err(format!("Unsafe remote name: {remote_name:?}").into());
    }
    let repo = validate_repo(repo_path)?;
    let local_branch = format!("pr/{number}");
    validate_ref_name(&local_branch)?;
    git_text_network(
        &repo,
        &["fetch", "--no-tags", "--", remote_name, fetch_refspec],
    )?;
    git_text(&repo, &["checkout", "-B", &local_branch, "FETCH_HEAD"])?;
    Ok(format!("Checked out {local_branch} from {remote_name}"))
}

/// Loads unified context for a non-GitHub forge (`GitLab` or `Bitbucket`) using [`ForgeProvider`].
pub fn load_non_github_forge_context(repo: &ForgeRepoRef) -> GitHubContext {
    match repo.kind {
        ForgeKind::GitLab => load_provider_context(&gitlab::GitLabProvider::new(), repo),
        ForgeKind::Bitbucket => load_provider_context(&bitbucket::BitbucketProvider::new(), repo),
        ForgeKind::GitHub => {
            let mut ctx =
                unavailable_forge_context("Use GitHub provider for GitHub remotes".into());
            ctx.host = repo.host.clone();
            ctx.owner = repo.owner.clone();
            ctx.repo = repo.name.clone();
            ctx.html_url = repo.html_url();
            ctx.forge_kind = Some(ForgeKind::GitHub);
            ctx.capabilities = Some(ForgeCapabilities::github());
            ctx
        }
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
    fn forge_capabilities_reflect_each_provider() {
        let gh = ForgeService::provider_for(ForgeKind::GitHub).capabilities();
        assert!(gh.pr_review);
        assert!(gh.draft_toggle);
        assert!(gh.pipeline_dispatch);
        assert!(gh.security_alerts);
        assert!(gh.avatars);
        assert_eq!(gh.merge_methods.len(), 3);

        let gl = ForgeService::provider_for(ForgeKind::GitLab).capabilities();
        assert!(gl.pr_review);
        assert!(gl.draft_toggle);
        assert!(gl.pipeline_dispatch);
        assert!(!gl.security_alerts);
        assert!(!gl.avatars);

        let bb = ForgeService::provider_for(ForgeKind::Bitbucket).capabilities();
        assert!(bb.pr_review);
        assert!(!bb.draft_toggle);
        assert!(bb.pipeline_dispatch);
        assert!(!bb.security_alerts);
        assert!(!bb.avatars);
    }

    #[test]
    fn rest_pr_action_validation_and_gate_argv_enforce_provider_rules() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".into(),
            owner: "acme".into(),
            name: "app".into(),
            full_path: "acme/app".into(),
        };
        let create = PrAction::Create {
            title: "Add feature".into(),
            body: "Details".into(),
            base: "main".into(),
            draft: true,
        };
        assert!(validate_rest_pr_action(&create).is_ok());
        assert_eq!(
            rest_pr_action_gate_argv(&repo, &create),
            vec!["forge", "git_lab", "pr", "create", "--base", "main"]
        );

        let empty_comment = PrAction::Review {
            number: 5,
            verdict: crate::github::PrReviewVerdict::Comment,
            body: "   ".into(),
        };
        assert!(validate_rest_pr_action(&empty_comment).is_err());

        let bad_merge = PrAction::Merge {
            number: 5,
            method: crate::github::PrMergeMethod::Squash,
            delete_branch: false,
            head_oid: "not-a-sha".into(),
        };
        assert!(validate_rest_pr_action(&bad_merge).is_err());
    }
}
