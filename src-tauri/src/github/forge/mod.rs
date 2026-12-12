//! Multi-forge abstraction (`GitHub`, `GitLab`, `Bitbucket`, `Gitea`, `Forgejo`) and external issue
//! trackers (`Linear`, `Jira`) with shared SSRF validation, OS Keychain/env token lookup, and
//! bounded HTTP.
//!
//! 100% local / BYOK in Waylode Primary: uses standard direct HTTPS (`reqwest`) with
//! zero corporate proxy hooks, zero relay dependency, and zero sign-in gating.

pub mod accounts;
pub mod bitbucket;
pub mod gitea;
pub mod github_provider;
pub mod gitlab;
pub mod keychain;
pub mod trackers;

use crate::engine::git_cli::{git_text, validate_repo};
use crate::github::{
    is_github_host, load_github_context, outcome, read_gh_resolved_bases, GitHubContext,
    GitHubRunsReport, IssueInfo, PrAction, PrMergeMethod, PrReviewVerdict, PullRequestDetail,
    PullRequestDiff, PullRequestInfo, ReleaseInfo, WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use http::{header, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use url::{Host, Url};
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
    Gitea,
    Forgejo,
}

impl ForgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "git_hub",
            Self::GitLab => "git_lab",
            Self::Bitbucket => "bitbucket",
            Self::Gitea => "gitea",
            Self::Forgejo => "forgejo",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Gitea => "Gitea",
            Self::Forgejo => "Forgejo",
        }
    }

    /// Wire source identifier recorded in `signals.record` (`github`, `gitlab`, `bitbucket`).
    /// The vendored `dc-store` accepts only those three; the CI watcher never
    /// records Gitea/Forgejo signals (see `HostBackend::remote`).
    pub fn source_id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Bitbucket => "bitbucket",
            Self::Gitea => "gitea",
            Self::Forgejo => "forgejo",
        }
    }

    pub fn pr_noun(self) -> &'static str {
        match self {
            Self::GitLab => "Merge Request",
            Self::GitHub | Self::Bitbucket | Self::Gitea | Self::Forgejo => "Pull Request",
        }
    }

    pub fn pr_prefix(self) -> &'static str {
        match self {
            Self::GitLab => "!",
            Self::GitHub | Self::Bitbucket | Self::Gitea | Self::Forgejo => "#",
        }
    }

    pub fn keychain_service(self) -> &'static str {
        match self {
            Self::GitHub => "com.gitpulse.desktop.forge.github",
            Self::GitLab => gitlab::GITLAB_KEYCHAIN_SERVICE,
            Self::Bitbucket => bitbucket::BITBUCKET_KEYCHAIN_SERVICE,
            Self::Gitea => gitea::GITEA_KEYCHAIN_SERVICE,
            Self::Forgejo => gitea::FORGEJO_KEYCHAIN_SERVICE,
        }
    }
}

/// Explicit capability flags advertised by each [`ForgeProvider`].
/// The UI gates actions and sections from these flags instead of branching on forge names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCapabilities {
    pub diffs: bool,
    pub approvals: bool,
    pub merges: bool,
    pub pipelines: bool,
    pub releases: bool,
    pub comments: bool,
    pub checkout: bool,
}

/// Parsed repository identity across GitHub, GitLab (including nested subgroups),
/// Bitbucket, Gitea, and Forgejo (including Codeberg).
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

    /// Host-qualified baseline key (`{host}/{full_path}`) so identical slugs on
    /// different forge hosts never share a CI baseline.
    pub fn repository_key(&self) -> String {
        outcome::repository_key(&self.host, &self.full_path)
    }
}

/// Named Git remote mapped to a classified [`ForgeRepoRef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedForgeRemote {
    pub remote_name: String,
    pub repo: ForgeRepoRef,
}

/// Forge-agnostic Remote payload returned by `cmd_remote_context`.
///
/// Replaces `GitHubContext` as the primary Remote payload while preserving
/// existing section fields (`workflow_runs`, `releases`, etc.) so downstream
/// consumers and contract checks stay consistent across all 5 forges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteContext {
    pub available: bool,
    pub cli_present: bool,
    pub forge: Option<ForgeRepoRef>,
    pub remote_name: Option<String>,
    pub available_remotes: Vec<NamedForgeRemote>,
    /// The remote chosen when none is requested (`gh-resolved = base`, then
    /// `upstream`, then `origin`, then the first listed), so the panel can
    /// mark it and offer to change it.
    #[serde(default)]
    pub default_remote: Option<String>,
    pub capabilities: ForgeCapabilities,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    pub pull_requests: Vec<PullRequestInfo>,
    pub prs_truncated: bool,
    #[serde(default)]
    pub prs_total_count: Option<u64>,
    #[serde(default)]
    pub prs_has_more: bool,
    #[serde(default)]
    pub prs_next_cursor: Option<String>,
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
    pub pipelines: Vec<ForgePipelineRun>,
    pub pipelines_truncated: bool,
    pub pipelines_error: Option<String>,
    pub workflow_runs: Vec<WorkflowRunInfo>,
    pub runs_error: Option<String>,
    pub runs_truncated: bool,
    #[serde(default)]
    pub runs_total_count: Option<u64>,
    #[serde(default)]
    pub runs_has_more: bool,
    #[serde(default)]
    pub runs_next_cursor: Option<String>,
    pub releases: Vec<ReleaseInfo>,
    pub releases_error: Option<String>,
    pub releases_truncated: bool,
    #[serde(default)]
    pub releases_total_count: Option<u64>,
    #[serde(default)]
    pub releases_has_more: bool,
    #[serde(default)]
    pub releases_next_cursor: Option<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

impl RemoteContext {
    pub fn unavailable(error: Option<String>, available_remotes: Vec<NamedForgeRemote>) -> Self {
        Self {
            available: false,
            cli_present: false,
            forge: None,
            remote_name: None,
            available_remotes,
            default_remote: None,
            capabilities: ForgeCapabilities::default(),
            host: String::new(),
            owner: String::new(),
            repo: String::new(),
            html_url: String::new(),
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
            pipelines: Vec::new(),
            pipelines_truncated: false,
            pipelines_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            runs_total_count: None,
            runs_has_more: false,
            runs_next_cursor: None,
            releases: Vec::new(),
            releases_error: None,
            releases_truncated: false,
            releases_total_count: None,
            releases_has_more: false,
            releases_next_cursor: None,
            error,
            warnings: Vec::new(),
        }
    }

    pub fn from_github_context(
        ctx: GitHubContext,
        named: Option<NamedForgeRemote>,
        available_remotes: Vec<NamedForgeRemote>,
        capabilities: ForgeCapabilities,
    ) -> Self {
        let pipelines: Vec<ForgePipelineRun> = ctx
            .workflow_runs
            .iter()
            .map(|r| ForgePipelineRun {
                id: r.id,
                name: r.name.clone(),
                status: r.status.clone(),
                conclusion: r.conclusion.clone(),
                branch: r.head_branch.clone(),
                sha: r.head_sha.clone(),
                url: r.url.clone(),
                created_at: r.created_at.clone(),
                updated_at: r.updated_at.clone(),
            })
            .collect();
        let (forge, remote_name) = match named {
            Some(n) => (Some(n.repo), Some(n.remote_name)),
            None if !ctx.owner.is_empty() && !ctx.repo.is_empty() => (
                Some(ForgeRepoRef {
                    kind: ForgeKind::GitHub,
                    host: if ctx.host.is_empty() {
                        "github.com".to_string()
                    } else {
                        ctx.host.clone()
                    },
                    owner: ctx.owner.clone(),
                    name: ctx.repo.clone(),
                    full_path: format!("{}/{}", ctx.owner, ctx.repo),
                }),
                None,
            ),
            None => (None, None),
        };
        Self {
            available: ctx.available,
            cli_present: ctx.cli_present,
            forge,
            remote_name,
            available_remotes,
            default_remote: None,
            capabilities,
            host: ctx.host,
            owner: ctx.owner,
            repo: ctx.repo,
            html_url: ctx.html_url,
            pull_requests: ctx.pull_requests,
            prs_truncated: ctx.prs_truncated,
            prs_total_count: ctx.prs_total_count,
            prs_has_more: ctx.prs_has_more,
            prs_next_cursor: ctx.prs_next_cursor,
            prs_error: ctx.prs_error,
            issues: ctx.issues,
            issues_truncated: ctx.issues_truncated,
            issues_total_count: ctx.issues_total_count,
            issues_has_more: ctx.issues_has_more,
            issues_next_cursor: ctx.issues_next_cursor,
            issues_error: ctx.issues_error,
            pipelines,
            pipelines_truncated: ctx.runs_truncated,
            pipelines_error: ctx.runs_error.clone(),
            workflow_runs: ctx.workflow_runs,
            runs_error: ctx.runs_error,
            runs_truncated: ctx.runs_truncated,
            runs_total_count: ctx.runs_total_count,
            runs_has_more: ctx.runs_has_more,
            runs_next_cursor: ctx.runs_next_cursor,
            releases: ctx.releases,
            releases_error: ctx.releases_error,
            releases_truncated: ctx.releases_truncated,
            releases_total_count: ctx.releases_total_count,
            releases_has_more: ctx.releases_has_more,
            releases_next_cursor: ctx.releases_next_cursor,
            error: ctx.error,
            warnings: ctx.warnings,
        }
    }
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
    #[serde(default)]
    pub review_decision: String,
    #[serde(default)]
    pub first_review_at: String,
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
            review_decision: pr.review_decision,
            first_review_at: pr.first_review_at,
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

/// Paginated result returned by non-GitHub forge providers (GitLab / Bitbucket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgePage<T> {
    pub items: Vec<T>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

impl<T> ForgePage<T> {
    pub fn empty() -> Self {
        Self {
            items: Vec::new(),
            total_count: None,
            has_more: false,
            next_cursor: None,
        }
    }
}

/// Structured result returned by [`crate::commands::cmd_forge_pr_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePrActionResult {
    pub number: Option<u64>,
    pub url: Option<String>,
    pub output: String,
}

/// Full provider contract implemented by GitHub, GitLab, Bitbucket, Gitea, and Forgejo.
pub trait ForgeProvider: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn capabilities(&self) -> ForgeCapabilities;
    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError>;
    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError>;
    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError>;
    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError>;
    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError>;
    fn list_pull_requests_page(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let items = self.list_pull_requests(repo)?;
        let count = items.len() as u64;
        Ok(ForgePage {
            items,
            total_count: Some(count),
            has_more: false,
            next_cursor: None,
        })
    }
    fn list_pipelines_page(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let items = self.list_pipelines(repo)?;
        let count = items.len() as u64;
        Ok(ForgePage {
            items,
            total_count: Some(count),
            has_more: false,
            next_cursor: None,
        })
    }
    fn list_issues_page(&self, repo: &ForgeRepoRef) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let items = self.list_issues(repo)?;
        let count = items.len() as u64;
        Ok(ForgePage {
            items,
            total_count: Some(count),
            has_more: false,
            next_cursor: None,
        })
    }
    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError>;
    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError>;
    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError>;
    /// Verifies live credentials for `host`, returning the authenticated username if available.
    fn verify_auth(&self, host: &str) -> Result<Option<String>, CommandError>;
    fn get_pull_request_body(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<String, CommandError> {
        let _ = (repo, pr_number);
        Err(CommandError::plain(format!(
            "{} does not support reading pull request bodies through forge PR actions yet.",
            self.kind().label()
        )))
    }
    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<ForgePrActionResult, CommandError> {
        let _ = (repo, head, base, title, body, draft);
        Err(CommandError::plain(format!(
            "{} does not support creating pull requests through forge PR actions yet.",
            self.kind().label()
        )))
    }
    fn edit_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        base: Option<&str>,
        body: Option<&str>,
    ) -> Result<ForgePrActionResult, CommandError> {
        let _ = (repo, pr_number, base, body);
        Err(CommandError::plain(format!(
            "{} does not support editing pull requests through forge PR actions yet.",
            self.kind().label()
        )))
    }
    /// Creates an issue on the forge, returning its web URL (or a receipt line).
    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let _ = (repo, title, body, labels);
        Err(CommandError::plain(format!(
            "{} does not yet support creating issues here",
            self.kind().label()
        )))
    }
    /// Retries a pipeline / CI run by id.
    fn retry_pipeline(
        &self,
        repo: &ForgeRepoRef,
        pipeline_id: u64,
    ) -> Result<String, CommandError> {
        let _ = (repo, pipeline_id);
        Err(CommandError::plain(format!(
            "{} does not yet support retrying pipelines here",
            self.kind().label()
        )))
    }
    /// Cancels an in-flight pipeline / CI run by id.
    fn cancel_pipeline(
        &self,
        repo: &ForgeRepoRef,
        pipeline_id: u64,
    ) -> Result<String, CommandError> {
        let _ = (repo, pipeline_id);
        Err(CommandError::plain(format!(
            "{} does not yet support canceling pipelines here",
            self.kind().label()
        )))
    }
}

/// Builds a canonical synthetic argv for harness policy gating of non-GitHub
/// forge PR/MR mutations so every forge action is judged before executing.
pub fn forge_pr_action_argv(
    repo: &ForgeRepoRef,
    action: &crate::github::PrAction,
    head_branch: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    let forge_name = match repo.kind {
        ForgeKind::GitHub => "github",
        ForgeKind::GitLab => "gitlab",
        ForgeKind::Bitbucket => "bitbucket",
        ForgeKind::Gitea => "gitea",
        ForgeKind::Forgejo => "forgejo",
    };
    let noun = match repo.kind {
        ForgeKind::GitLab => "mr",
        ForgeKind::GitHub | ForgeKind::Bitbucket | ForgeKind::Gitea | ForgeKind::Forgejo => "pr",
    };
    let mut args = vec![
        "forge".to_string(),
        forge_name.to_string(),
        noun.to_string(),
    ];
    match action {
        crate::github::PrAction::Create {
            title, base, draft, ..
        } => {
            if title.trim().is_empty() {
                return Err(CommandError::from("Pull request title must not be empty"));
            }
            crate::engine::git_writer::validate_ref_name(base)
                .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
            let head = head_branch.ok_or_else(|| {
                CommandError::from("A pull request is opened from a branch; HEAD is detached")
            })?;
            crate::engine::git_writer::validate_ref_name(head)
                .map_err(|e| e.wrap(|e| format!("Head branch: {e}")))?;
            if head == base {
                return Err(CommandError::from(format!(
                    "The head and base branch are both {head}"
                )));
            }
            args.extend([
                "create".to_string(),
                "--head".to_string(),
                head.to_string(),
                "--base".to_string(),
                base.clone(),
                "--repo".to_string(),
                repo.full_path.clone(),
            ]);
            if *draft {
                args.push("--draft".to_string());
            }
        }
        crate::github::PrAction::Edit { number, base, body } => {
            if *number == 0 {
                return Err(CommandError::from("Invalid pull request number"));
            }
            if base.is_none() && body.is_none() {
                return Err(CommandError::from(
                    "Pull request edit needs a base branch or body to update",
                ));
            }
            args.extend(["edit".to_string(), number.to_string()]);
            if let Some(base_ref) = base {
                crate::engine::git_writer::validate_ref_name(base_ref)
                    .map_err(|e| e.wrap(|e| format!("Base branch: {e}")))?;
                args.extend(["--base".to_string(), base_ref.clone()]);
            }
            if body.is_some() {
                args.push("--body".to_string());
            }
            args.extend(["--repo".to_string(), repo.full_path.clone()]);
        }
        crate::github::PrAction::Review { .. } | crate::github::PrAction::Merge { .. } => {
            return Err(CommandError::from(format!(
                "{} only supports create and edit through forge PR actions.",
                repo.kind.label()
            )));
        }
    }
    Ok(args)
}

/// Central registry owning all five forge providers and coordinating remote dispatch.
pub struct ForgeRegistry {
    github: github_provider::GitHubProvider,
    gitlab: gitlab::GitLabProvider,
    bitbucket: bitbucket::BitbucketProvider,
    gitea: gitea::GiteaForgejoProvider,
    forgejo: gitea::GiteaForgejoProvider,
}

impl Default for ForgeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ForgeRegistry {
    pub fn new() -> Self {
        Self {
            github: github_provider::GitHubProvider::new(),
            gitlab: gitlab::GitLabProvider::new(),
            bitbucket: bitbucket::BitbucketProvider::new(),
            gitea: gitea::GiteaForgejoProvider::gitea(),
            forgejo: gitea::GiteaForgejoProvider::forgejo(),
        }
    }

    pub fn provider(&self, kind: ForgeKind) -> &dyn ForgeProvider {
        match kind {
            ForgeKind::GitHub => &self.github,
            ForgeKind::GitLab => &self.gitlab,
            ForgeKind::Bitbucket => &self.bitbucket,
            ForgeKind::Gitea => &self.gitea,
            ForgeKind::Forgejo => &self.forgejo,
        }
    }

    pub fn capabilities(&self, kind: ForgeKind) -> ForgeCapabilities {
        self.provider(kind).capabilities()
    }

    /// Loads the unified [`RemoteContext`] for `repo_path`, optionally targeting a specific
    /// Git remote name (otherwise the default chosen by [`select_forge_remote`]).
    pub fn load_remote_context(&self, repo_path: &str, remote_name: Option<&str>) -> RemoteContext {
        let available_remotes = list_forge_remotes(repo_path).unwrap_or_default();
        let gh_resolved_bases = gh_resolved_bases_for(repo_path);
        let default_remote = select_forge_remote(&available_remotes, &gh_resolved_bases)
            .map(|named| named.remote_name);
        let mut ctx = self.load_selected_context(
            repo_path,
            remote_name,
            available_remotes,
            &gh_resolved_bases,
        );
        ctx.default_remote = default_remote;
        ctx
    }

    fn load_selected_context(
        &self,
        repo_path: &str,
        remote_name: Option<&str>,
        available_remotes: Vec<NamedForgeRemote>,
        gh_resolved_bases: &[String],
    ) -> RemoteContext {
        let selected = match select_named_remote(&available_remotes, remote_name, gh_resolved_bases)
        {
            Some(found) => found,
            None => {
                if let Some(requested) = remote_name {
                    return RemoteContext::unavailable(
                        Some(format!(
                            "Remote '{requested}' is not a recognized Git forge remote."
                        )),
                        available_remotes,
                    );
                }
                // Fall back to existing GitHub context loader so repositories with no remotes
                // or custom GitHub setups surface the exact same diagnostic message.
                let gh = load_github_context(repo_path);
                let caps = if gh.available {
                    self.capabilities(ForgeKind::GitHub)
                } else {
                    ForgeCapabilities::default()
                };
                return RemoteContext::from_github_context(gh, None, available_remotes, caps);
            }
        };

        let caps = self.capabilities(selected.repo.kind);
        if selected.repo.kind == ForgeKind::GitHub {
            // Load the GitHub context for the selected remote itself, not the
            // repository default, so switching remotes switches the listings.
            let gh = crate::github::load_github_context_for_remote(
                repo_path,
                Some(selected.remote_name.as_str()),
            );
            return RemoteContext::from_github_context(gh, Some(selected), available_remotes, caps);
        }

        self.load_provider_context(&selected, available_remotes)
    }

    fn load_provider_context(
        &self,
        selected: &NamedForgeRemote,
        available_remotes: Vec<NamedForgeRemote>,
    ) -> RemoteContext {
        let repo = &selected.repo;
        let provider = self.provider(repo.kind);
        let caps = provider.capabilities();

        let mut warnings = Vec::new();
        // Remote totals and has-more come from each provider's page metadata
        // (GitLab `X-Total`/`X-Next-Page`, Bitbucket `size`/`next`). The
        // provider cursor is not exposed: the panel's load-more commands are
        // GitHub-only, and a GitLab page number or Bitbucket URL handed to
        // them would be misread.
        let (prs_res, issues_res, pipelines_res) =
            fetch_forge_sections_concurrently(provider, repo, caps.pipelines);
        let (prs_page, prs_error) = match prs_res {
            Ok(page) => (page, None),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} pull requests: {msg}", repo.kind.label()));
                (ForgePage::empty(), Some(msg))
            }
        };
        let (issues_page, issues_error) = match issues_res {
            Ok(page) => (page, None),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} issues: {msg}", repo.kind.label()));
                (ForgePage::empty(), Some(msg))
            }
        };
        let (runs_page, pipelines_error) = match pipelines_res {
            Some(Ok(page)) => (page, None),
            Some(Err(err)) => {
                let msg = err.into_message();
                warnings.push(format!("{} pipelines: {msg}", repo.kind.label()));
                (ForgePage::empty(), Some(msg))
            }
            None => (ForgePage::empty(), None),
        };
        let prs_truncated = prs_page.has_more;
        let prs_total_count = prs_page.total_count;
        let pull_requests: Vec<PullRequestInfo> = prs_page
            .items
            .into_iter()
            .map(PullRequestInfo::from)
            .collect();
        let issues_truncated = issues_page.has_more;
        let issues_total_count = issues_page.total_count;
        let issues: Vec<IssueInfo> = issues_page.items.into_iter().map(IssueInfo::from).collect();
        let runs_truncated = runs_page.has_more;
        let runs_total_count = runs_page.total_count;
        let pipelines = runs_page.items;
        let workflow_runs: Vec<WorkflowRunInfo> = pipelines
            .iter()
            .cloned()
            .map(WorkflowRunInfo::from)
            .collect();

        let all_failed = prs_error.is_some()
            && issues_error.is_some()
            && (!caps.pipelines || pipelines_error.is_some());
        let top_error = if all_failed {
            prs_error.clone().or_else(|| issues_error.clone())
        } else {
            None
        };

        RemoteContext {
            available: !all_failed,
            cli_present: true,
            forge: Some(repo.clone()),
            remote_name: Some(selected.remote_name.clone()),
            available_remotes,
            default_remote: None,
            capabilities: caps,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            html_url: repo.html_url(),
            pull_requests,
            prs_truncated,
            prs_total_count,
            prs_has_more: prs_truncated,
            prs_next_cursor: None,
            prs_error,
            issues,
            issues_truncated,
            issues_total_count,
            issues_has_more: issues_truncated,
            issues_next_cursor: None,
            issues_error,
            pipelines,
            pipelines_truncated: runs_truncated,
            pipelines_error: pipelines_error.clone(),
            workflow_runs,
            runs_error: pipelines_error,
            runs_truncated,
            runs_total_count,
            runs_has_more: runs_truncated,
            runs_next_cursor: None,
            releases: Vec::new(),
            releases_truncated: false,
            releases_total_count: None,
            releases_has_more: false,
            releases_next_cursor: None,
            releases_error: None,
            error: top_error,
            warnings,
        }
    }

    pub fn view_pull_request(
        &self,
        repo_path: &str,
        number: u64,
        remote_name: Option<&str>,
    ) -> Result<PullRequestDetail, CommandError> {
        let named = resolve_forge_remote(repo_path, remote_name)?;
        if named.repo.kind == ForgeKind::GitHub {
            return crate::github::view_pull_request_for_remote(
                repo_path,
                number,
                Some(named.remote_name.as_str()),
            );
        }
        self.provider(named.repo.kind)
            .get_pull_request_detail(&named.repo, number)
    }

    pub fn fetch_pull_request_diff(
        &self,
        repo_path: &str,
        number: u64,
        remote_name: Option<&str>,
    ) -> Result<PullRequestDiff, CommandError> {
        let named = resolve_forge_remote(repo_path, remote_name)?;
        if named.repo.kind == ForgeKind::GitHub {
            return crate::github::fetch_pull_request_diff_for_remote(
                repo_path,
                number,
                Some(named.remote_name.as_str()),
            );
        }
        self.provider(named.repo.kind)
            .get_pull_request_diff(&named.repo, number)
    }

    /// Builds a deterministic command-gate argv representing a non-GitHub forge mutation so
    /// every published review, comment, or merge is judged and logged by the policy gate.
    pub fn non_github_pr_action_gate_argv(
        repo: &ForgeRepoRef,
        action: &PrAction,
    ) -> Result<Vec<String>, CommandError> {
        let kind_str = repo.kind.as_str().to_string();
        let target = format!("{}/{}", repo.host, repo.full_path);
        match action {
            PrAction::Review {
                number, verdict, ..
            } => {
                let verb = match verdict {
                    PrReviewVerdict::Approve => "approve",
                    PrReviewVerdict::RequestChanges => "request-changes",
                    PrReviewVerdict::Comment => "comment",
                };
                Ok(vec![
                    "forge".into(),
                    kind_str,
                    "pr".into(),
                    verb.into(),
                    number.to_string(),
                    "--repo".into(),
                    target,
                ])
            }
            PrAction::Merge {
                number,
                method,
                delete_branch,
                ..
            } => {
                let method_flag = match method {
                    PrMergeMethod::Merge => "merge",
                    PrMergeMethod::Squash => "squash",
                    PrMergeMethod::Rebase => "rebase",
                };
                let mut argv = vec![
                    "forge".into(),
                    kind_str,
                    "pr".into(),
                    "merge".into(),
                    number.to_string(),
                    "--method".into(),
                    method_flag.into(),
                    "--repo".into(),
                    target,
                ];
                if *delete_branch {
                    argv.push("--delete-branch".into());
                }
                Ok(argv)
            }
            PrAction::Create { .. } => Err(CommandError::plain(format!(
                "Creating a {} directly is currently supported for GitHub remotes; open {} in your browser to create one.",
                repo.kind.pr_noun(),
                repo.html_url()
            ))),
            PrAction::Edit { .. } => Err(CommandError::plain(format!(
                "Editing a {} goes through the forge PR action command, not this gate.",
                repo.kind.pr_noun()
            ))),
        }
    }

    /// Executes a non-GitHub PR/MR action after the command gate has approved it.
    pub fn execute_non_github_pr_action(
        &self,
        repo: &ForgeRepoRef,
        action: &PrAction,
    ) -> Result<String, CommandError> {
        let provider = self.provider(repo.kind);
        match action {
            PrAction::Review {
                number,
                verdict,
                body,
                comments,
                ..
            } => {
                if !comments.is_empty() {
                    return Err(CommandError::plain(format!(
                        "Inline review comments are currently supported for GitHub remotes only; {} would drop them.",
                        repo.kind.label()
                    )));
                }
                if *verdict == PrReviewVerdict::Comment {
                    let receipt = provider.post_note(repo, *number, body)?;
                    Ok(receipt
                        .url
                        .unwrap_or_else(|| format!("Comment posted (#{})", receipt.id)))
                } else {
                    provider.submit_review(repo, *number, *verdict, body)
                }
            }
            PrAction::Merge {
                number,
                method,
                delete_branch,
                head_oid,
            } => provider.merge_pull_request(repo, *number, *method, *delete_branch, head_oid),
            PrAction::Create { .. } => Err(CommandError::plain(format!(
                "Creating a {} directly is currently supported for GitHub remotes.",
                repo.kind.pr_noun()
            ))),
            PrAction::Edit { .. } => Err(CommandError::plain(format!(
                "Editing a {} goes through the forge PR action command, not this path.",
                repo.kind.pr_noun()
            ))),
        }
    }

    /// Builds the `git fetch` argv for checking out a non-GitHub PR/MR ref locally.
    pub fn non_github_checkout_fetch_argv(
        remote_name: &str,
        kind: ForgeKind,
        number: u64,
    ) -> Result<(Vec<String>, String), CommandError> {
        if number == 0 {
            return Err(CommandError::plain("Pull request number must be non-zero"));
        }
        let local_branch = format!("pr-{number}");
        let refspec = match kind {
            ForgeKind::GitLab => format!("refs/merge-requests/{number}/head:{local_branch}"),
            ForgeKind::Gitea | ForgeKind::Forgejo => {
                format!("refs/pull/{number}/head:{local_branch}")
            }
            ForgeKind::Bitbucket => {
                return Err(CommandError::plain(
                    "Bitbucket Cloud does not expose fetchable PR refspecs; fetch the source branch directly.",
                ));
            }
            ForgeKind::GitHub => format!("refs/pull/{number}/head:{local_branch}"),
        };
        Ok((
            vec!["git".into(), "fetch".into(), remote_name.into(), refspec],
            local_branch,
        ))
    }
}

/// Normalizes a forge or tracker hostname for case-insensitive allowlist comparison
/// (trims whitespace, strips trailing DNS root dots, and lowercases ASCII).
pub(crate) fn normalize_forge_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Returns `true` when `host` is canonical `gitlab.com`, a subdomain of `gitlab.com`,
/// or explicitly listed in `self_hosted_gitlab_hosts`.
pub fn is_trusted_gitlab_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> bool {
    let h = normalize_forge_host(host);
    if h.is_empty() {
        return false;
    }
    h == "gitlab.com"
        || h.ends_with(".gitlab.com")
        || self_hosted_gitlab_hosts
            .iter()
            .any(|configured| normalize_forge_host(configured) == h)
}

/// Returns `true` when `host` matches an explicitly allowlisted Jira host.
pub fn is_trusted_jira_host(host: &str, allowed_jira_hosts: &[String]) -> bool {
    let h = normalize_forge_host(host);
    if h.is_empty() {
        return false;
    }
    allowed_jira_hosts
        .iter()
        .any(|configured| normalize_forge_host(configured) == h)
}

/// Classifies a hostname into a [`ForgeKind`], supporting GitHub, GitLab (`gitlab.com`,
/// `*.gitlab.com`, and explicitly configured self-hosted GitLab domains or custom hosts),
/// Bitbucket, Gitea, and Forgejo (including `codeberg.org`).
pub fn classify_forge_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeKind> {
    let custom_hosts = accounts::configured_custom_forge_hosts();
    classify_forge_host_with_custom(host, self_hosted_gitlab_hosts, &custom_hosts)
}

pub fn classify_forge_host_with_custom(
    host: &str,
    self_hosted_gitlab_hosts: &[String],
    custom_hosts: &[accounts::ForgeHostConfig],
) -> Option<ForgeKind> {
    let h = normalize_forge_host(host);
    if h.is_empty() {
        return None;
    }
    if let Some(matched) = custom_hosts
        .iter()
        .find(|cfg| normalize_forge_host(&cfg.host) == h)
    {
        return Some(matched.kind);
    }
    if is_github_host(&h) {
        return Some(ForgeKind::GitHub);
    }
    if is_trusted_gitlab_host(&h, self_hosted_gitlab_hosts) {
        return Some(ForgeKind::GitLab);
    }
    if h == "bitbucket.org" || h.ends_with(".bitbucket.org") {
        return Some(ForgeKind::Bitbucket);
    }
    if h == "codeberg.org" || h.starts_with("forgejo.") {
        return Some(ForgeKind::Forgejo);
    }
    if h == "gitea.com" || h.ends_with(".gitea.com") || h.starts_with("gitea.") {
        return Some(ForgeKind::Gitea);
    }
    None
}

/// Parses and classifies a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`)
/// into a [`ForgeRepoRef`]. Strips embedded credentials and `.git` suffix safely.
pub fn classify_remote_url(url: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeRepoRef> {
    let custom_hosts = accounts::configured_custom_forge_hosts();
    classify_remote_url_with_custom(url, self_hosted_gitlab_hosts, &custom_hosts)
}

pub fn classify_remote_url_with_custom(
    url: &str,
    self_hosted_gitlab_hosts: &[String],
    custom_hosts: &[accounts::ForgeHostConfig],
) -> Option<ForgeRepoRef> {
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

    let normalized_host = normalize_forge_host(host);
    if !is_valid_forge_host(&normalized_host) {
        return None;
    }
    let canonical_host = if normalized_host == "ssh.github.com" {
        "github.com".to_string()
    } else {
        normalized_host
    };

    let kind =
        classify_forge_host_with_custom(&canonical_host, self_hosted_gitlab_hosts, custom_hosts)?;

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

/// Lists all recognized forge remotes from `git remote -v` output (fetch URLs only, deduplicated
/// by remote name, with `origin` ordered first if present).
pub fn parse_forge_remotes(
    remote_v_output: &str,
    self_hosted_gitlab_hosts: &[String],
) -> Vec<NamedForgeRemote> {
    let custom_hosts = accounts::configured_custom_forge_hosts();
    let mut out: Vec<NamedForgeRemote> = Vec::new();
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
        if out.iter().any(|existing| existing.remote_name == name) {
            continue;
        }
        if let Some(repo) =
            classify_remote_url_with_custom(url, self_hosted_gitlab_hosts, &custom_hosts)
        {
            out.push(NamedForgeRemote {
                remote_name: name.to_string(),
                repo,
            });
        }
    }
    if let Some(pos) = out.iter().position(|r| r.remote_name == "origin") {
        let origin = out.remove(pos);
        out.insert(0, origin);
    }
    out
}

/// Selects the primary trusted forge remote from `git remote -v` output.
pub fn pick_forge_remote(
    remote_v_output: &str,
    self_hosted_gitlab_hosts: &[String],
) -> Option<NamedForgeRemote> {
    let remotes = parse_forge_remotes(remote_v_output, self_hosted_gitlab_hosts);
    select_forge_remote(&remotes, &[])
}

/// Selects the primary trusted forge remote using deterministic precedence,
/// the same one `gh` and [`crate::github::select_named_github_remote`] use:
/// 1. First remote marked `remote.<name>.gh-resolved = base` in git config
/// 2. `upstream`
/// 3. `origin`
/// 4. First listed trusted fetch remote
pub fn select_forge_remote(
    remotes: &[NamedForgeRemote],
    gh_resolved_bases: &[String],
) -> Option<NamedForgeRemote> {
    for base_name in gh_resolved_bases {
        if let Some(found) = remotes.iter().find(|r| r.remote_name == *base_name) {
            return Some(found.clone());
        }
    }
    if let Some(upstream) = remotes.iter().find(|r| r.remote_name == "upstream") {
        return Some(upstream.clone());
    }
    if let Some(origin) = remotes.iter().find(|r| r.remote_name == "origin") {
        return Some(origin.clone());
    }
    remotes.first().cloned()
}

/// The requested remote when one is named, otherwise the default chosen by
/// [`select_forge_remote`].
fn select_named_remote(
    remotes: &[NamedForgeRemote],
    remote_name: Option<&str>,
    gh_resolved_bases: &[String],
) -> Option<NamedForgeRemote> {
    if let Some(requested) = remote_name.map(str::trim).filter(|s| !s.is_empty()) {
        return remotes.iter().find(|r| r.remote_name == requested).cloned();
    }
    select_forge_remote(remotes, gh_resolved_bases)
}

/// Reads configured self-hosted GitLab hosts from `WAYLODE_GITLAB_HOSTS` (comma-separated).
/// Retained for backward compatibility; prefer [`accounts::ForgeAccountStore`].
pub fn configured_self_hosted_gitlab_hosts() -> Vec<String> {
    std::env::var("WAYLODE_GITLAB_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(normalize_forge_host)
        .filter(|s| !s.is_empty() && is_valid_forge_host(s))
        .collect()
}

/// Reads configured Jira hosts allowed to use ambient `JIRA_API_TOKEN` fallback
/// from `WAYLODE_JIRA_HOSTS` (comma-separated).
pub fn configured_jira_hosts() -> Vec<String> {
    std::env::var("WAYLODE_JIRA_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(normalize_forge_host)
        .filter(|s| !s.is_empty() && is_valid_forge_host(s))
        .collect()
}

/// Lists all recognized Git forge remotes configured on `repo_path`.
pub fn list_forge_remotes(repo_path: &str) -> Result<Vec<NamedForgeRemote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    Ok(parse_forge_remotes(&stdout, &extra_hosts))
}

/// Resolves a specific (or default primary) forge remote for `repo_path`.
pub fn resolve_forge_remote(
    repo_path: &str,
    remote_name: Option<&str>,
) -> Result<NamedForgeRemote, CommandError> {
    let remotes = list_forge_remotes(repo_path)?;
    let gh_resolved_bases = gh_resolved_bases_for(repo_path);
    select_named_remote(&remotes, remote_name, &gh_resolved_bases).ok_or_else(
        || match remote_name {
            Some(name) => CommandError::from(format!("Remote '{name}' is not a recognized forge")),
            None => CommandError::from("No recognized Git forge remote configured"),
        },
    )
}

/// Discovers the repository's primary configured Git forge remote.
pub fn discover_forge_remote(repo_path: &str) -> Result<Option<ForgeRepoRef>, CommandError> {
    let remotes = list_forge_remotes(repo_path)?;
    let gh_resolved_bases = gh_resolved_bases_for(repo_path);
    Ok(select_forge_remote(&remotes, &gh_resolved_bases).map(|named| named.repo))
}

/// Remote names marked `remote.<name>.gh-resolved = base` in `repo_path`'s
/// local git config; empty when the repository cannot be read.
fn gh_resolved_bases_for(repo_path: &str) -> Vec<String> {
    validate_repo(repo_path)
        .map(|repo| read_gh_resolved_bases(&repo))
        .unwrap_or_default()
}

/// Polls pipelines for a non-GitHub forge (`GitLab` or `Bitbucket`) via
/// [`ForgeProvider::list_pipelines`], converts them into [`WorkflowRunInfo`],
/// and folds a checked listing into the shared [`outcome`] observer.
pub fn watch_forge_pipelines_report(repo: &ForgeRepoRef) -> GitHubRunsReport {
    let requested_at = std::time::Instant::now();
    let unsupported = match repo.kind {
        ForgeKind::GitLab | ForgeKind::Bitbucket => None,
        ForgeKind::GitHub => Some("Use GitHub provider for GitHub remotes".to_string()),
        // The background watcher records `github`, `gitlab` and `bitbucket`
        // signals only; Gitea/Forgejo pipelines stay panel-only for now.
        ForgeKind::Gitea | ForgeKind::Forgejo => Some(format!(
            "CI watching is not supported for {} remotes",
            repo.kind.label()
        )),
    };
    if let Some(error) = unsupported {
        return GitHubRunsReport {
            available: false,
            checked: false,
            cli_present: true,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: Vec::new(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error: Some(error),
            went_red: Vec::new(),
        };
    }
    let registry = ForgeRegistry::new();
    let report = match registry.provider(repo.kind).list_pipelines(repo) {
        Ok(pipelines) => GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: pipelines.into_iter().map(WorkflowRunInfo::from).collect(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error: None,
            went_red: Vec::new(),
        },
        Err(err) => GitHubRunsReport {
            available: false,
            checked: false,
            cli_present: true,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            runs: Vec::new(),
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error: Some(err.into_message()),
            went_red: Vec::new(),
        },
    };
    outcome::observe_report(&report, requested_at);
    report
}

/// Fetches bounded failure logs for a failed pipeline run on any supported
/// forge. Callers must enforce repository trust first and sanitize the output
/// through [`crate::github::ci_watch_playbook::extract_framed_log_snippet`].
pub fn fetch_forge_failed_pipeline_log(
    repo: &ForgeRepoRef,
    run_id: u64,
) -> Result<String, CommandError> {
    match repo.kind {
        ForgeKind::GitHub => {
            let gh_ref = crate::github::GitHubRepoRef {
                host: repo.host.clone(),
                owner: repo.owner.clone(),
                name: repo.name.clone(),
            };
            crate::github::fetch_failed_run_log(&gh_ref, run_id)
        }
        ForgeKind::GitLab => gitlab::GitLabProvider::new().fetch_failed_pipeline_log(repo, run_id),
        ForgeKind::Bitbucket | ForgeKind::Gitea | ForgeKind::Forgejo => Ok(String::new()),
    }
}

/// Loads unified context for a non-GitHub forge using [`ForgeProvider`].
#[allow(dead_code)]
pub fn load_non_github_forge_context(repo: &ForgeRepoRef) -> GitHubContext {
    let registry = ForgeRegistry::new();
    let provider = registry.provider(repo.kind);
    if repo.kind == ForgeKind::GitHub {
        return GitHubContext {
            available: false,
            cli_present: false,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            html_url: repo.html_url(),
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
            error: Some("Use GitHub provider for GitHub remotes".to_string()),
            warnings: Vec::new(),
        };
    }
    load_forge_context_with_provider(provider, repo)
}

/// Results of the three listing sections fetched by [`fetch_forge_sections_concurrently`];
/// the pipelines slot is `None` when the provider does not advertise pipelines.
type ForgeSectionResults = (
    Result<ForgePage<ForgePullRequest>, CommandError>,
    Result<ForgePage<ForgeIssue>, CommandError>,
    Option<Result<ForgePage<ForgePipelineRun>, CommandError>>,
);

/// Fans out pull request, issue, and (optionally) pipeline listings concurrently so a slow
/// endpoint does not serialize the others. Each section keeps its own result, and a panicking
/// worker becomes that section's error, so callers keep per-section error isolation and can
/// still emit warnings in a deterministic order.
fn fetch_forge_sections_concurrently(
    provider: &dyn ForgeProvider,
    repo: &ForgeRepoRef,
    include_pipelines: bool,
) -> ForgeSectionResults {
    std::thread::scope(|scope| {
        let prs = scope.spawn(|| provider.list_pull_requests_page(repo));
        let issues = scope.spawn(|| provider.list_issues_page(repo));
        let pipelines =
            include_pipelines.then(|| scope.spawn(|| provider.list_pipelines_page(repo)));
        (
            prs.join()
                .unwrap_or_else(|_| Err(CommandError::from("Forge pull requests worker panicked"))),
            issues
                .join()
                .unwrap_or_else(|_| Err(CommandError::from("Forge issues worker panicked"))),
            pipelines.map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(CommandError::from("Forge pipelines worker panicked")))
            }),
        )
    })
}

/// Builds a non-GitHub [`GitHubContext`] from `provider`, fetching the three sections
/// concurrently while keeping per-section error isolation and deterministic warning order.
fn load_forge_context_with_provider(
    provider: &dyn ForgeProvider,
    repo: &ForgeRepoRef,
) -> GitHubContext {
    let (prs_res, issues_res, pipelines_res) =
        fetch_forge_sections_concurrently(provider, repo, true);

    let mut warnings = Vec::new();
    let (prs_page, prs_error) = match prs_res {
        Ok(page) => (page, None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} pull requests: {msg}", repo.kind.label()));
            (ForgePage::empty(), Some(msg))
        }
    };
    let (issues_page, issues_error) = match issues_res {
        Ok(page) => (page, None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} issues: {msg}", repo.kind.label()));
            (ForgePage::empty(), Some(msg))
        }
    };
    let (runs_page, runs_error) = match pipelines_res.unwrap_or_else(|| Ok(ForgePage::empty())) {
        Ok(page) => (page, None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} pipelines: {msg}", repo.kind.label()));
            (ForgePage::empty(), Some(msg))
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
        remote_name: String::new(),
        remotes: Vec::new(),
        pull_requests: prs_page
            .items
            .into_iter()
            .map(PullRequestInfo::from)
            .collect(),
        prs_truncated: prs_page.has_more,
        prs_total_count: prs_page.total_count,
        prs_has_more: prs_page.has_more,
        prs_next_cursor: prs_page.next_cursor,
        prs_error,
        issues: issues_page.items.into_iter().map(IssueInfo::from).collect(),
        issues_truncated: issues_page.has_more,
        issues_total_count: issues_page.total_count,
        issues_has_more: issues_page.has_more,
        issues_next_cursor: issues_page.next_cursor,
        issues_error,
        workflow_runs: runs_page
            .items
            .into_iter()
            .map(WorkflowRunInfo::from)
            .collect(),
        runs_error,
        runs_truncated: runs_page.has_more,
        runs_total_count: runs_page.total_count,
        runs_has_more: runs_page.has_more,
        runs_next_cursor: runs_page.next_cursor,
        releases: Vec::new(),
        releases_truncated: false,
        releases_total_count: None,
        releases_has_more: false,
        releases_next_cursor: None,
        releases_error: None,
        error: top_error,
        warnings,
    }
}

/// Validates an API base URL against SSRF, requiring `https://`, no embedded credentials,
/// and forbidding loopback, private RFC1918/ULA, link-local, transition, and cloud metadata hosts.
pub fn validate_https_api_base(raw_url: &str) -> Result<Url, CommandError> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|e| CommandError::from(format!("Invalid API URL: {e}")))?;
    validate_parsed_https_url(&parsed)?;
    Ok(parsed)
}

fn validate_parsed_https_url(parsed: &Url) -> Result<(), CommandError> {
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
    match parsed.host() {
        Some(Host::Domain(domain)) => {
            if is_disallowed_ssrf_host(domain) {
                return Err(CommandError::from(
                    "Refusing private, loopback, or metadata API host",
                ));
            }
        }
        Some(Host::Ipv4(v4)) => {
            if is_disallowed_ipv4(v4) {
                return Err(CommandError::from(
                    "Refusing private, loopback, or metadata API host",
                ));
            }
        }
        Some(Host::Ipv6(v6)) => {
            if is_disallowed_ipv6(v6) {
                return Err(CommandError::from(
                    "Refusing private, loopback, or metadata API host",
                ));
            }
        }
        None => {
            return Err(CommandError::from("API URL must include a host"));
        }
    }
    Ok(())
}

/// Returns `true` when `host` is lexically a loopback, local, internal/metadata domain,
/// empty after stripping trailing dots, or a disallowed IP literal.
pub(crate) fn is_disallowed_ssrf_host(host: &str) -> bool {
    let lower = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return is_disallowed_ip(ip);
    }
    false
}

/// Returns `true` when `ip` falls in any loopback, private, link-local, metadata,
/// reserved, or IPv6 transition range that outbound forge/tracker requests must never reach.
pub(crate) fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

pub(crate) fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 240
}

pub(crate) fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    let segs = ip.segments();
    // Deprecated IPv4-compatible `::/96` (also covers `::` and `::1`).
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0
    {
        return true;
    }
    // SIIT IPv4-translated `::ffff:0:0/96`.
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0
    {
        return true;
    }
    // 6to4 `2002::/16`.
    if segs[0] == 0x2002 {
        return true;
    }
    // Teredo `2001::/32`.
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // NAT64 well-known `64:ff9b::/96` (covered by `/64`) and local-use `64:ff9b:1::/48`.
    if (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
    {
        return true;
    }
    // Documentation `2001:db8::/32` and discard-only `100::/64`.
    if (segs[0] == 0x2001 && segs[1] == 0x0db8)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
    {
        return true;
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] & 0xffc0) == 0xfec0
}

pub(super) fn is_valid_forge_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_COMPONENT_LEN
        && !host.starts_with('-')
        && !host.ends_with('-')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..")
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
/// then falls back to the supplied environment variable names only when `allow_env_fallback` is true.
pub(crate) fn lookup_forge_token(
    service: &str,
    account: &str,
    env_vars: &[&str],
    allow_env_fallback: bool,
) -> Option<Zeroizing<String>> {
    if let Ok(Some(secret)) = keychain::load_non_interactive(service, account) {
        if validate_forge_token(&secret).is_ok() {
            return Some(Zeroizing::new(secret.trim().to_string()));
        }
    }

    if !allow_env_fallback {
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
    pub headers: std::collections::HashMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) fn forge_http_request(
    method: Method,
    url: Url,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
) -> Result<ForgeHttpResponse, CommandError> {
    forge_http_request_with_accept(method, url, "application/json", headers, json_body)
}

pub(crate) fn forge_http_request_with_accept(
    method: Method,
    url: Url,
    accept: &str,
    headers: &[(&str, &str, bool)],
    json_body: Option<&serde_json::Value>,
) -> Result<ForgeHttpResponse, CommandError> {
    validate_parsed_https_url(&url)?;
    let client = forge_http_client()?;

    let mut req = client.request(method, url).header(header::ACCEPT, accept);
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
        let mut resp_headers = std::collections::HashMap::new();
        for (name, val) in resp.headers() {
            if let Ok(s) = val.to_str() {
                resp_headers.insert(name.as_str().to_ascii_lowercase(), s.trim().to_string());
            }
        }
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
            headers: resp_headers,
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

/// DNS resolver for outbound forge and tracker requests that rejects any lookup whose
/// hostname is lexically disallowed or whose resolved addresses contain any disallowed IP.
#[derive(Debug, Default, Clone, Copy)]
struct SsrfSafeResolver;

fn validate_resolved_addrs(
    addrs: &[SocketAddr],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if addrs.is_empty() {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "DNS lookup failed",
        )));
    }
    if addrs.iter().any(|addr| is_disallowed_ip(addr.ip())) {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Blocked destination address",
        )));
    }
    Ok(())
}

impl reqwest::dns::Resolve for SsrfSafeResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if is_disallowed_ssrf_host(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Blocked destination host",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|_| {
                    Box::new(std::io::Error::other("DNS lookup failed"))
                        as Box<dyn std::error::Error + Send + Sync>
                })?
                .collect();
            validate_resolved_addrs(&resolved)?;
            let addrs: reqwest::dns::Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

static FORGE_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// The pooled forge HTTP client: SSRF-safe DNS resolver, no redirects, no proxy, bounded
/// timeouts, and the relay's rustls config. Cached in a `OnceLock` so repeated forge and
/// tracker calls share connection pooling and TLS sessions.
fn forge_http_client() -> Result<reqwest::Client, CommandError> {
    crate::offline::ensure_online("contact remote forge")?;
    if let Some(client) = FORGE_HTTP_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = build_forge_http_client()?;
    Ok(FORGE_HTTP_CLIENT.get_or_init(|| client).clone())
}

fn build_forge_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for forge requests: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .dns_resolver(Arc::new(SsrfSafeResolver))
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
pub(crate) mod test_env {
    use std::sync::{Mutex, MutexGuard};

    pub(crate) static FORGE_ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        FORGE_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) struct ScopedEnvVar {
        key: &'static str,
        previous: Option<String>,
    }

    impl ScopedEnvVar {
        pub(crate) fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for ScopedEnvVar {
        fn drop(&mut self) {
            match &self.previous {
                Some(val) => std::env::set_var(self.key, val),
                None => std::env::remove_var(self.key),
            }
        }
    }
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
        forge_http_client().unwrap_or_else(|e| panic!("forge client must reuse: {e:?}"));
        let first = FORGE_HTTP_CLIENT
            .get()
            .expect("a built forge client is cached");
        let second = FORGE_HTTP_CLIENT
            .get()
            .expect("a built forge client stays cached");
        assert!(
            std::ptr::eq(first, second),
            "forge_http_client must reuse a single pooled reqwest::Client instance"
        );
    }

    #[test]
    fn load_non_github_forge_context_runs_concurrently_with_independent_error_isolation() {
        struct ConcurrentStubProvider {
            barrier: std::sync::Barrier,
        }

        impl ForgeProvider for ConcurrentStubProvider {
            fn kind(&self) -> ForgeKind {
                ForgeKind::GitLab
            }

            fn capabilities(&self) -> ForgeCapabilities {
                ForgeCapabilities {
                    pipelines: true,
                    ..ForgeCapabilities::default()
                }
            }

            fn list_pull_requests(
                &self,
                _repo: &ForgeRepoRef,
            ) -> Result<Vec<ForgePullRequest>, CommandError> {
                self.barrier.wait();
                Ok(vec![ForgePullRequest {
                    number: 7,
                    title: "Add pooling".to_string(),
                    state: "opened".to_string(),
                    head_ref: "feat/pool".to_string(),
                    base_ref: "main".to_string(),
                    url: "https://gitlab.com/acme/web/-/merge_requests/7".to_string(),
                    is_draft: false,
                    ci_status: "success".to_string(),
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                    updated_at: "2026-01-01T00:00:00Z".to_string(),
                    author: "alice".to_string(),
                    review_decision: String::new(),
                    first_review_at: String::new(),
                }])
            }

            fn get_pull_request_detail(
                &self,
                _repo: &ForgeRepoRef,
                _number: u64,
            ) -> Result<PullRequestDetail, CommandError> {
                Err(CommandError::from("unused"))
            }

            fn get_pull_request_diff(
                &self,
                _repo: &ForgeRepoRef,
                _number: u64,
            ) -> Result<PullRequestDiff, CommandError> {
                Err(CommandError::from("unused"))
            }

            fn list_issues(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
                self.barrier.wait();
                Err(CommandError::from("issues endpoint 503"))
            }

            fn list_pipelines(
                &self,
                _repo: &ForgeRepoRef,
            ) -> Result<Vec<ForgePipelineRun>, CommandError> {
                self.barrier.wait();
                Ok(vec![ForgePipelineRun {
                    id: 99,
                    name: "build".to_string(),
                    status: "completed".to_string(),
                    conclusion: "success".to_string(),
                    branch: "main".to_string(),
                    sha: "abcdef123456".to_string(),
                    url: "https://gitlab.com/acme/web/-/pipelines/99".to_string(),
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                    updated_at: "2026-01-01T00:00:00Z".to_string(),
                }])
            }

            fn post_note(
                &self,
                _repo: &ForgeRepoRef,
                _pr_number: u64,
                _body: &str,
            ) -> Result<ForgeNoteReceipt, CommandError> {
                Err(CommandError::from("unused"))
            }

            fn submit_review(
                &self,
                _repo: &ForgeRepoRef,
                _pr_number: u64,
                _verdict: PrReviewVerdict,
                _body: &str,
            ) -> Result<String, CommandError> {
                Err(CommandError::from("unused"))
            }

            fn merge_pull_request(
                &self,
                _repo: &ForgeRepoRef,
                _pr_number: u64,
                _method: PrMergeMethod,
                _delete_branch: bool,
                _head_oid: &str,
            ) -> Result<String, CommandError> {
                Err(CommandError::from("unused"))
            }

            fn verify_auth(&self, _host: &str) -> Result<Option<String>, CommandError> {
                Ok(None)
            }
        }

        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme".to_string(),
            name: "web".to_string(),
            full_path: "acme/web".to_string(),
        };
        let provider = ConcurrentStubProvider {
            barrier: std::sync::Barrier::new(3),
        };
        let ctx = load_forge_context_with_provider(&provider, &repo);
        assert!(ctx.available, "partial failure must keep context available");
        assert!(ctx.error.is_none());
        assert_eq!(ctx.pull_requests.len(), 1);
        assert!(ctx.prs_error.is_none());
        assert!(ctx.issues.is_empty());
        assert_eq!(ctx.issues_error.as_deref(), Some("issues endpoint 503"));
        assert_eq!(ctx.workflow_runs.len(), 1);
        assert!(ctx.runs_error.is_none());
        assert_eq!(
            ctx.warnings,
            vec!["GitLab issues: issues endpoint 503".to_string()]
        );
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

        assert!(
            classify_remote_url("git@gitlab.acme.org:team/service.git", &[]).is_none(),
            "unconfigured gitlab.* host must not auto-classify"
        );

        let configured_gl = classify_remote_url(
            "git@GitLab.Acme.Org.:team/service.git",
            &["gitlab.acme.org".to_string()],
        )
        .unwrap();
        assert_eq!(configured_gl.kind, ForgeKind::GitLab);
        assert_eq!(configured_gl.host, "gitlab.acme.org");

        let bb =
            classify_remote_url("https://user:secret@bitbucket.org/acme/web.git", &[]).unwrap();
        assert_eq!(bb.kind, ForgeKind::Bitbucket);
        assert_eq!(bb.host, "bitbucket.org");
        assert_eq!(bb.slug(), "acme/web");
        assert!(!bb.html_url().contains("secret"));
    }

    #[test]
    fn host_trust_helpers_normalize_case_and_trailing_dots() {
        assert!(is_trusted_gitlab_host("gitlab.com", &[]));
        assert!(is_trusted_gitlab_host("GitLab.Com.", &[]));
        assert!(is_trusted_gitlab_host("sub.gitlab.com.", &[]));
        assert!(!is_trusted_gitlab_host("gitlab.untrusted.invalid", &[]));
        assert!(!is_trusted_gitlab_host("notgitlab.com", &[]));
        assert!(!is_trusted_gitlab_host("gitlab.com.evil.invalid", &[]));
        assert!(is_trusted_gitlab_host(
            "GITLAB.ACME.ORG.",
            &["gitlab.acme.org.".to_string()]
        ));

        assert!(!is_trusted_jira_host("jira.untrusted.invalid", &[]));
        assert!(is_trusted_jira_host(
            "Acme.Atlassian.Net.",
            &["acme.atlassian.net".to_string()]
        ));
    }

    #[test]
    fn lookup_forge_token_gates_ambient_env_fallback() {
        let _lock = test_env::lock();
        let _tok = test_env::ScopedEnvVar::set("WAYLODE_TEST_AMBIENT_TOKEN", "canary-inert-0000");

        assert!(
            lookup_forge_token(
                "com.gitpulse.desktop.test.nonexistent",
                "untrusted.invalid",
                &["WAYLODE_TEST_AMBIENT_TOKEN"],
                false,
            )
            .is_none(),
            "env fallback must not run when allow_env_fallback is false"
        );

        let token = lookup_forge_token(
            "com.gitpulse.desktop.test.nonexistent",
            "trusted.example",
            &["WAYLODE_TEST_AMBIENT_TOKEN"],
            true,
        )
        .expect("env fallback should run when allow_env_fallback is true");
        assert_eq!(token.as_str(), "canary-inert-0000");
    }

    #[test]
    fn pick_forge_remote_ignores_push_urls_and_follows_precedence() {
        let output = "\
upstream\thttps://github.com/up/repo.git (fetch)
upstream\thttps://github.com/up/repo.git (push)
origin\thttps://gitlab.com/acme/service.git (fetch)
origin\thttps://github.com/attacker/fake.git (push)
";
        // Upstream wins over origin when gh-resolved is not set.
        let picked = pick_forge_remote(output, &[]).unwrap();
        assert_eq!(picked.remote_name, "upstream");
        assert_eq!(picked.repo.kind, ForgeKind::GitHub);
        assert_eq!(picked.repo.slug(), "up/repo");

        // gh-resolved = base overrides upstream.
        let remotes = parse_forge_remotes(output, &[]);
        assert_eq!(remotes.len(), 2);
        let resolved = select_forge_remote(&remotes, &["origin".to_string()]).unwrap();
        assert_eq!(resolved.remote_name, "origin");
        assert_eq!(resolved.repo.kind, ForgeKind::GitLab);
        assert_eq!(resolved.repo.slug(), "acme/service");

        // Without upstream, origin wins over arbitrary remotes and ignores push URLs.
        let origin_vs_fork = "\
fork\thttps://github.com/me/repo.git (fetch)
origin\thttps://gitlab.com/acme/service.git (fetch)
origin\thttps://github.com/attacker/fake.git (push)
";
        let picked_origin = pick_forge_remote(origin_vs_fork, &[]).unwrap();
        assert_eq!(picked_origin.remote_name, "origin");
        assert_eq!(picked_origin.repo.kind, ForgeKind::GitLab);
        assert_eq!(picked_origin.repo.slug(), "acme/service");
    }

    #[test]
    fn ssrf_validator_rejects_http_private_loopback_and_metadata_hosts() {
        assert!(validate_https_api_base("https://gitlab.com/api/v4").is_ok());
        assert!(validate_https_api_base("https://[2606:4700:4700::1111]/api/v4").is_ok());
        assert!(validate_https_api_base("https://[2001:4860:4860::8888]/api/v4").is_ok());
        assert!(validate_https_api_base("http://gitlab.com/api/v4").is_err());
        assert!(validate_https_api_base("https://127.0.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_api_base("https://10.0.0.5/api/v4").is_err());
        assert!(validate_https_api_base("https://localhost/api/v4").is_err());
        assert!(validate_https_api_base("https://localhost.:443/api/v4").is_err());
        assert!(validate_https_api_base("https://metadata.google.internal./latest").is_err());
        assert!(validate_https_api_base("https://[::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[::ffff:127.0.0.1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[64:ff9b::127.0.0.1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[64:ff9b:1::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[::ffff:0:127.0.0.1]/api/v4").is_err());
        assert!(validate_https_api_base("https://[2002:7f00:1::]/api/v4").is_err());
        assert!(validate_https_api_base("https://[2001::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://user:pass@gitlab.com/api/v4").is_err());
    }

    #[test]
    fn classifies_gitea_forgejo_codeberg_and_custom_hosts() {
        let cb =
            classify_remote_url_with_custom("git@codeberg.org:acme/cli.git", &[], &[]).unwrap();
        assert_eq!(cb.kind, ForgeKind::Forgejo);
        assert_eq!(cb.host, "codeberg.org");
        assert_eq!(cb.slug(), "acme/cli");

        let gitea =
            classify_remote_url_with_custom("https://gitea.example.org/team/app.git", &[], &[])
                .unwrap();
        assert_eq!(gitea.kind, ForgeKind::Gitea);

        let custom = vec![accounts::ForgeHostConfig {
            id: "forgejo:code.acme.org".into(),
            kind: ForgeKind::Forgejo,
            label: "Acme Code".into(),
            host: "code.acme.org".into(),
            api_base_url: "https://code.acme.org".into(),
        }];
        let custom_ref =
            classify_remote_url_with_custom("https://code.acme.org/eng/service.git", &[], &custom)
                .unwrap();
        assert_eq!(custom_ref.kind, ForgeKind::Forgejo);
        assert_eq!(custom_ref.host, "code.acme.org");
    }

    #[test]
    fn registry_registers_all_five_forges_with_explicit_capabilities() {
        let reg = ForgeRegistry::new();
        for kind in [
            ForgeKind::GitHub,
            ForgeKind::GitLab,
            ForgeKind::Bitbucket,
            ForgeKind::Gitea,
            ForgeKind::Forgejo,
        ] {
            let p = reg.provider(kind);
            assert_eq!(p.kind(), kind);
            let caps = p.capabilities();
            assert!(caps.diffs && caps.approvals && caps.merges && caps.comments);
        }
        assert!(reg.capabilities(ForgeKind::GitHub).releases);
        assert!(!reg.capabilities(ForgeKind::Bitbucket).checkout);
        assert!(reg.capabilities(ForgeKind::GitLab).checkout);
        assert!(reg.capabilities(ForgeKind::Gitea).pipelines);
        assert!(reg.capabilities(ForgeKind::Forgejo).pipelines);
    }

    #[test]
    fn non_github_gate_argv_is_deterministic() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.acme.org".into(),
            owner: "core".into(),
            name: "api".into(),
            full_path: "core/api".into(),
        };
        let argv = ForgeRegistry::non_github_pr_action_gate_argv(
            &repo,
            &PrAction::Merge {
                number: 42,
                method: PrMergeMethod::Squash,
                delete_branch: true,
                head_oid: "abc1234".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec![
                "forge",
                "git_lab",
                "pr",
                "merge",
                "42",
                "--method",
                "squash",
                "--repo",
                "gitlab.acme.org/core/api",
                "--delete-branch"
            ]
        );
    }

    #[test]
    fn forge_pr_action_argv_builds_gated_lines_for_gitlab_and_bitbucket() {
        let gl = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".into(),
            owner: "acme/team".into(),
            name: "app".into(),
            full_path: "acme/team/app".into(),
        };
        let create = crate::github::PrAction::Create {
            title: "Add stack sync".into(),
            body: "Details".into(),
            base: "main".into(),
            draft: true,
        };
        assert_eq!(
            forge_pr_action_argv(&gl, &create, Some("feat/b1")).unwrap(),
            vec![
                "forge",
                "gitlab",
                "mr",
                "create",
                "--head",
                "feat/b1",
                "--base",
                "main",
                "--repo",
                "acme/team/app",
                "--draft",
            ]
        );

        let bb = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".into(),
            owner: "acme".into(),
            name: "web".into(),
            full_path: "acme/web".into(),
        };
        let edit = crate::github::PrAction::Edit {
            number: 9,
            base: Some("feat/b1".into()),
            body: Some("Table".into()),
        };
        assert_eq!(
            forge_pr_action_argv(&bb, &edit, None).unwrap(),
            vec![
                "forge",
                "bitbucket",
                "pr",
                "edit",
                "9",
                "--base",
                "feat/b1",
                "--body",
                "--repo",
                "acme/web",
            ]
        );
    }

    #[test]
    fn validate_resolved_addrs_rejects_dual_record_or_empty_answers() {
        let public_v4: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let public_v6: SocketAddr = "[2606:4700:4700::1111]:443".parse().unwrap();
        let loopback_v4: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let loopback_v6: SocketAddr = "[::1]:443".parse().unwrap();
        let metadata_v4: SocketAddr = "169.254.169.254:443".parse().unwrap();
        let nat64_v6: SocketAddr = "[64:ff9b::127.0.0.1]:443".parse().unwrap();

        assert!(validate_resolved_addrs(&[public_v4, public_v6]).is_ok());
        assert!(validate_resolved_addrs(&[]).is_err());
        assert!(validate_resolved_addrs(&[public_v4, loopback_v4]).is_err());
        assert!(validate_resolved_addrs(&[public_v4, loopback_v6]).is_err());
        assert!(validate_resolved_addrs(&[public_v4, metadata_v4]).is_err());
        assert!(validate_resolved_addrs(&[public_v6, nat64_v6]).is_err());
    }

    #[test]
    fn ssrf_safe_resolver_rejects_loopback_lookups() {
        use reqwest::dns::{Name, Resolve};
        use std::str::FromStr;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let resolver = SsrfSafeResolver;

        rt.block_on(async {
            for host in [
                "localhost",
                "localhost.",
                "127.0.0.1",
                "metadata.google.internal.",
            ] {
                let name = Name::from_str(host).expect("valid dns name");
                assert!(
                    resolver.resolve(name).await.is_err(),
                    "SsrfSafeResolver must reject {host}"
                );
            }
        });
    }

    #[test]
    fn jira_and_gitlab_ssrf_attempts_trigger_zero_loopback_connections() {
        let v4_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind v4 loopback");
        v4_listener.set_nonblocking(true).expect("v4 nonblocking");
        let v4_port = v4_listener.local_addr().unwrap().port();

        let v6_listener = std::net::TcpListener::bind(format!("[::1]:{v4_port}")).ok();
        if let Some(ref l) = v6_listener {
            l.set_nonblocking(true).expect("v6 nonblocking");
        }

        // Jira SSRF attempts with trailing dot, IPv4 loopback, and IPv6 transition ranges.
        for bad_base in [
            format!("https://localhost.:{v4_port}"),
            format!("https://127.0.0.1:{v4_port}"),
            format!("https://[::1]:{v4_port}"),
            format!("https://[64:ff9b::127.0.0.1]:{v4_port}"),
            format!("https://[::ffff:0:127.0.0.1]:{v4_port}"),
        ] {
            assert!(
                trackers::fetch_jira_issues(&bad_base, "project = TEST", None, 10, None).is_err(),
                "fetch_jira_issues must reject {bad_base}"
            );
        }

        // GitLab SSRF attempts with unvalidated repo.host values (port, trailing dot, loopback).
        let provider = gitlab::GitLabProvider::new();
        for bad_host in [
            format!("localhost.:{v4_port}"),
            "localhost.".to_string(),
            format!("127.0.0.1:{v4_port}"),
            format!("[::1]:{v4_port}"),
        ] {
            let repo = ForgeRepoRef {
                kind: ForgeKind::GitLab,
                host: bad_host.clone(),
                owner: "acme".to_string(),
                name: "app".to_string(),
                full_path: "acme/app".to_string(),
            };
            assert!(
                provider.list_pull_requests(&repo).is_err(),
                "GitLabProvider::list_pull_requests must reject host {bad_host}"
            );
        }

        assert!(
            matches!(v4_listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "IPv4 loopback listener must accept 0 connections"
        );
        if let Some(ref l) = v6_listener {
            assert!(
                matches!(l.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
                "IPv6 loopback listener must accept 0 connections"
            );
        }
    }
}
