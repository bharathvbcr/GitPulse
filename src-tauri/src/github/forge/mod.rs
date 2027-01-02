// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-forge abstraction (`GitHub`, `GitLab`, `Bitbucket`) and external issue trackers
//! (`Linear`, `Jira`) with shared SSRF validation, OS Keychain/env token lookup, and bounded HTTP.
//!
//! 100% local / BYOK in Waylode Primary: uses standard direct HTTPS (`reqwest`) with
//! zero corporate proxy hooks, zero relay dependency, and zero sign-in gating.

pub mod bitbucket;
pub mod credentials;
pub mod gitlab;
pub mod keychain;
pub mod trackers;

use crate::engine::git_cli::{git_text, validate_repo};
use crate::github::{
    bounded_pr_page_size, is_github_host, outcome, remote_choice, ssh_alias, validate_gh_body,
    GitHubContext, IssueInfo, PrMergeMethod, PrState, PullRequestDetail, PullRequestDiff,
    PullRequestInfo, PullRequestPage, WorkflowRunInfo, PR_PAGE_DEFAULT_SIZE,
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
    /// Head commit SHA (`diff_refs.head_sha` / `sha` on GitLab, `source.commit.hash` on Bitbucket).
    #[serde(default)]
    pub head_oid: String,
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
            head_owner: pr.author.clone(),
            head_oid: pr.head_oid,
            author: pr.author,
            // These forges' listings do not say how large the change is.
            additions: None,
            deletions: None,
            changed_files: None,
            assignees: Vec::new(),
            labels: Vec::new(),
            checks_passed: 0,
            checks_failed: 0,
            checks_pending: 0,
            checks_total: 0,
            checks_truncated: false,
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
            assignees: Vec::new(),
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

/// One paginated slice of pull requests / merge requests returned by a
/// non-GitHub [`ForgeProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePullRequestPage {
    pub items: Vec<ForgePullRequest>,
    pub has_next_page: bool,
    pub next_cursor: Option<String>,
    pub total_count: Option<u64>,
}

/// Declares which pull/merge request lifecycle operations a [`ForgeProvider`]
/// supports so the Remote panel hides unsupported controls instead of showing
/// broken or mislabelled actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ForgeCapabilities {
    pub view_detail: bool,
    pub view_diff: bool,
    pub create: bool,
    pub approve: bool,
    pub merge: bool,
    pub inline_threads: bool,
    pub check_logs: bool,
    pub update_branch: bool,
}

impl ForgeCapabilities {
    /// Full capability set supported by the GitHub CLI provider.
    pub const fn github() -> Self {
        Self {
            view_detail: true,
            view_diff: true,
            create: true,
            approve: true,
            merge: true,
            inline_threads: true,
            check_logs: true,
            update_branch: true,
        }
    }

    /// Capabilities supported by the GitLab REST v4 provider.
    pub const fn gitlab() -> Self {
        Self {
            view_detail: true,
            view_diff: true,
            create: true,
            approve: true,
            merge: true,
            inline_threads: false,
            check_logs: false,
            update_branch: false,
        }
    }

    /// Capabilities currently supported by the Bitbucket 2.0 provider.
    /// Lifecycle mutations stay false until Bitbucket endpoints land.
    pub const fn bitbucket() -> Self {
        Self {
            view_detail: false,
            view_diff: false,
            create: false,
            approve: false,
            merge: false,
            inline_threads: false,
            check_logs: false,
            update_branch: false,
        }
    }
}

/// Parameters for opening a new pull/merge request through a [`ForgeProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeCreatePrInput {
    pub title: String,
    pub body: String,
    pub source_branch: String,
    pub target_branch: String,
    pub draft: bool,
    pub labels: Vec<String>,
}

/// Parameters for merging a pull/merge request pinned to its reviewed head SHA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeMergePrInput {
    pub head_oid: String,
    pub method: PrMergeMethod,
    pub delete_branch: bool,
}

/// One page of a listing, and whether the forge holds more than the page.
pub type ForgeListing<T> = Result<(Vec<T>, bool), CommandError>;

/// Common provider interface implemented by GitLab and Bitbucket (and extensible to GitHub).
pub trait ForgeProvider: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn capabilities(&self) -> ForgeCapabilities;
    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        state: PrState,
        cursor: Option<&str>,
        page_size: usize,
    ) -> Result<ForgePullRequestPage, CommandError>;
    fn list_pipelines(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgePipelineRun>;
    fn list_issues(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgeIssue>;
    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError>;

    fn view_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        Err(CommandError::plain(format!(
            "{} does not support viewing {} details yet.",
            self.kind().label(),
            self.kind().pr_noun().to_ascii_lowercase()
        )))
    }

    fn fetch_pull_request_diff(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        Err(CommandError::plain(format!(
            "{} does not support viewing {} diffs yet.",
            self.kind().label(),
            self.kind().pr_noun().to_ascii_lowercase()
        )))
    }

    fn create_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        _input: &ForgeCreatePrInput,
    ) -> Result<ForgePullRequest, CommandError> {
        Err(CommandError::plain(format!(
            "{} does not support creating {}s yet.",
            self.kind().label(),
            self.kind().pr_noun().to_ascii_lowercase()
        )))
    }

    fn approve_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
        _expected_head_oid: &str,
    ) -> Result<String, CommandError> {
        Err(CommandError::plain(format!(
            "{} does not support approving {}s yet.",
            self.kind().label(),
            self.kind().pr_noun().to_ascii_lowercase()
        )))
    }

    fn merge_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
        _input: &ForgeMergePrInput,
    ) -> Result<String, CommandError> {
        Err(CommandError::plain(format!(
            "{} does not support merging {}s yet.",
            self.kind().label(),
            self.kind().pr_noun().to_ascii_lowercase()
        )))
    }
}

/// Whether a GitLab token from the environment may be sent to `host`: gitlab.com,
/// or a host the person listed. A remote's host name is written by whoever wrote
/// the repository, so a name that merely starts with `gitlab.` proves nothing.
pub(crate) fn is_trusted_gitlab_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    // The suffix means nothing on text that is not a host name:
    // `evil.example/x.gitlab.com` would send the request to evil.example.
    is_valid_forge_host(&h)
        && (h == "gitlab.com"
            || h.ends_with(".gitlab.com")
            || self_hosted_gitlab_hosts
                .iter()
                .any(|configured| configured.trim().eq_ignore_ascii_case(&h)))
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
    if h.starts_with("gitlab.") || is_trusted_gitlab_host(&h, self_hosted_gitlab_hosts) {
        return Some(ForgeKind::GitLab);
    }
    if h == "bitbucket.org" || h.ends_with(".bitbucket.org") {
        return Some(ForgeKind::Bitbucket);
    }
    None
}

/// Parses and classifies a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`)
/// into a [`ForgeRepoRef`]. Strips embedded credentials and `.git` suffix safely, and follows
/// an SSH host alias to the host it names in the person's own ssh configuration.
pub fn classify_remote_url(url: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeRepoRef> {
    classify_remote_url_with(url, self_hosted_gitlab_hosts, &ssh_alias::resolve_ssh_host)
}

fn classify_remote_url_with(
    url: &str,
    self_hosted_gitlab_hosts: &[String],
    resolve: &dyn Fn(&str) -> Option<String>,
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

    let classified = |candidate: &str| {
        is_valid_forge_host(candidate)
            && classify_forge_host(candidate, self_hosted_gitlab_hosts).is_some()
    };
    let aliased = if ssh_alias::is_ssh_remote_url(trimmed) && !ssh_alias::is_hosted_forge(host) {
        // A host already recognized as written keeps its name unless the alias
        // says it is a hosted service itself (`Host gitlab.com-work`).
        resolve(host).filter(|to| ssh_alias::is_hosted_forge(to) || !classified(host))
    } else {
        None
    };
    let host = aliased.as_deref().unwrap_or(host);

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
    Ok(discover_named_forge_remote(repo_path)?.map(|named| named.repo))
}

/// [`discover_forge_remote`] with the name of the git remote it was read from.
pub(crate) fn discover_named_forge_remote(
    repo_path: &str,
) -> Result<Option<NamedForgeRemote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (remote_v, choice) = remote_choice::read(&repo)?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    let picked = pick_forge_remote(&remote_v, &extra_hosts);
    // On GitHub, the choice every GitHub feature follows decides which remote.
    // It never moves a checkout off the GitLab or Bitbucket remote it is on.
    match picked {
        Some(named) if named.repo.kind == ForgeKind::GitHub => {
            let chosen = remote_choice::pick(&remote_v, &choice)
                .filter(|chosen| chosen.name != named.remote_name);
            Ok(Some(match chosen {
                Some(chosen) => NamedForgeRemote {
                    remote_name: chosen.name,
                    repo: ForgeRepoRef {
                        kind: ForgeKind::GitHub,
                        full_path: chosen.github.slug(),
                        host: chosen.github.host.to_ascii_lowercase(),
                        owner: chosen.github.owner,
                        name: chosen.github.name,
                    },
                },
                None => named,
            }))
        }
        picked => Ok(picked),
    }
}

/// Refuses to open a pull or merge request from `branch` when that branch is
/// pushed to another project than `named`: only its bare name is sent, which
/// would mean whatever `named` has under it. `head_remote` is the remote the
/// branch is pushed to for this request. Without it, git's configuration and
/// what was last seen on the remotes say where the branch is; a branch they say
/// nothing about is left to the forge.
pub(crate) fn ensure_head_in_project(
    repo_path: &str,
    named: &NamedForgeRemote,
    branch: &str,
    head_remote: Option<&str>,
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let pushed_to = match head_remote.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => match branch_push_remote(&repo, &named.remote_name, branch)? {
            Some(name) => name,
            None => return Ok(()),
        },
    };
    let remote_v = git_text(&repo, &["remote", "-v"])?;
    if pushes_to_project(
        &remote_v,
        &pushed_to,
        &named.repo,
        &configured_self_hosted_gitlab_hosts(),
    ) {
        return Ok(());
    }
    let noun = named.repo.kind.pr_noun().to_ascii_lowercase();
    Err(CommandError::plain(format!(
        "A {noun} into {} cannot be opened from `{branch}` on the remote `{pushed_to}`: that remote does not push to this project, and opening one from a fork is not supported on {} yet. Push `{branch}` to {0} first, then try again.",
        named.repo.slug(),
        named.repo.kind.label()
    )))
}

/// The remote git pushes `branch` to. None when git names no remote, or when the
/// branch is on `home` whatever git names: there at its local tip, or there and
/// never seen on the remote git names.
fn branch_push_remote(
    repo: &std::path::Path,
    home: &str,
    branch: &str,
) -> Result<Option<String>, CommandError> {
    let local = format!("refs/heads/{branch}");
    let listed = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(push:remotename)",
            &local,
        ],
    )?;
    let Some((tip, configured)) = listed.trim().split_once(' ') else {
        return Ok(None);
    };
    // `.` is a branch that follows another local one.
    if matches!(configured, "" | ".") {
        return Ok(None);
    }
    if configured == home {
        return Ok(Some(home.to_string()));
    }
    let on_home = format!("refs/remotes/{home}/{branch}");
    let on_configured = format!("refs/remotes/{configured}/{branch}");
    let seen = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            &on_home,
            &on_configured,
        ],
    )?;
    let oid_of = |wanted: &str| {
        seen.lines()
            .filter_map(|line| line.trim().split_once(' '))
            .find_map(|(oid, name)| (name == wanted).then_some(oid))
    };
    let at_home =
        oid_of(&on_home).is_some_and(|oid| oid == tip || oid_of(&on_configured).is_none());
    Ok((!at_home).then(|| configured.to_string()))
}

/// Whether one of the URLs `remote` pushes to is `project`. A remote can push to
/// another repository than it fetches from.
fn pushes_to_project(
    remote_v: &str,
    remote: &str,
    project: &ForgeRepoRef,
    self_hosted_gitlab_hosts: &[String],
) -> bool {
    remote_v
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (name, url) = (parts.next()?, parts.next()?);
            (name == remote && parts.next() == Some("(push)")).then_some(url)
        })
        .filter_map(|url| classify_remote_url(url, self_hosted_gitlab_hosts))
        .any(|pushed| {
            pushed.kind == project.kind
                && pushed.host.eq_ignore_ascii_case(&project.host)
                && pushed.full_path.eq_ignore_ascii_case(&project.full_path)
        })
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
                remote_name: String::new(),
                viewer_login: None,
                pull_requests: Vec::new(),
                prs_truncated: false,
                prs_end_cursor: None,
                prs_total_count: None,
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
                remotes: Vec::new(),
                forge_kind: ForgeKind::GitHub,
                capabilities: ForgeCapabilities::github(),
            };
        }
    };
    forge_context(provider.as_ref(), repo)
}

/// The three listings of one forge repository as one context. A listing cut at
/// its first page says so, never passing for all there is.
fn forge_context(provider: &dyn ForgeProvider, repo: &ForgeRepoRef) -> GitHubContext {
    let mut warnings = Vec::new();
    let (pull_requests, prs_truncated, prs_end_cursor, prs_total_count, prs_error) =
        match provider.list_pull_requests(repo, PrState::Open, None, PR_PAGE_DEFAULT_SIZE) {
            Ok(page) => (
                page.items.into_iter().map(PullRequestInfo::from).collect(),
                page.has_next_page,
                page.next_cursor,
                page.total_count,
                None,
            ),
            Err(err) => {
                let msg = err.into_message();
                warnings.push(format!("{} pull requests: {msg}", repo.kind.label()));
                (Vec::new(), false, None, None, Some(msg))
            }
        };
    let (issues, issues_truncated, issues_error) = match provider.list_issues(repo) {
        Ok((list, more)) => (list.into_iter().map(IssueInfo::from).collect(), more, None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} issues: {msg}", repo.kind.label()));
            (Vec::new(), false, Some(msg))
        }
    };
    let (workflow_runs, runs_truncated, runs_error) = match provider.list_pipelines(repo) {
        Ok((runs, more)) => (
            runs.into_iter().map(WorkflowRunInfo::from).collect(),
            more,
            None,
        ),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("{} pipelines: {msg}", repo.kind.label()));
            (Vec::new(), false, Some(msg))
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
        viewer_login: None,
        pull_requests,
        prs_truncated,
        prs_end_cursor,
        prs_total_count,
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
        remotes: Vec::new(),
        forge_kind: repo.kind,
        capabilities: provider.capabilities(),
    }
}

/// Returns the non-GitHub [`ForgeProvider`] for `kind`, or an error for GitHub.
pub fn non_github_provider(kind: ForgeKind) -> Result<Box<dyn ForgeProvider>, CommandError> {
    match kind {
        ForgeKind::GitLab => Ok(Box::new(gitlab::GitLabProvider::new())),
        ForgeKind::Bitbucket => Ok(Box::new(bitbucket::BitbucketProvider::new())),
        ForgeKind::GitHub => Err(CommandError::from("Use GitHub provider for GitHub remotes")),
    }
}

/// Fetches a single pull/merge request detail from a non-GitHub forge.
pub fn view_non_github_pr(
    repo: &ForgeRepoRef,
    number: u64,
) -> Result<PullRequestDetail, CommandError> {
    let provider = non_github_provider(repo.kind)?;
    provider.view_pull_request(repo, number)
}

/// Fetches a unified diff for a pull/merge request from a non-GitHub forge.
pub fn fetch_non_github_pr_diff(
    repo: &ForgeRepoRef,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    let provider = non_github_provider(repo.kind)?;
    provider.fetch_pull_request_diff(repo, number)
}

/// Fetches a single paginated slice of pull requests for a GitLab or Bitbucket
/// repository, normalizing the response into [`PullRequestPage`].
pub fn load_non_github_pr_page(
    repo: &ForgeRepoRef,
    state: PrState,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<PullRequestPage, CommandError> {
    let provider: Box<dyn ForgeProvider> = match repo.kind {
        ForgeKind::GitLab => Box::new(gitlab::GitLabProvider::new()),
        ForgeKind::Bitbucket => Box::new(bitbucket::BitbucketProvider::new()),
        ForgeKind::GitHub => {
            return Err(CommandError::from("Use GitHub provider for GitHub remotes"))
        }
    };
    let page =
        provider.list_pull_requests(repo, state, cursor, bounded_pr_page_size(Some(page_size)))?;
    Ok(PullRequestPage {
        pull_requests: page.items.into_iter().map(PullRequestInfo::from).collect(),
        has_next_page: page.has_next_page,
        end_cursor: page.next_cursor,
        total_count: page.total_count,
        state,
    })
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

/// Returns `true` when `host` is lexically a loopback, local, or metadata domain,
/// empty after stripping trailing dots, or a disallowed IP literal.
fn is_disallowed_ssrf_host(host: &str) -> bool {
    let lower = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        // Not every `.internal` name: a company's own GitLab may live under one.
        || (lower.ends_with(".internal") && lower.contains("metadata"))
    {
        return true;
    }
    lower.parse::<IpAddr>().is_ok_and(is_disallowed_ip)
}

/// Returns `true` when `ip` falls in any loopback, private, link-local, metadata,
/// reserved, or IPv6 transition range that outbound forge/tracker requests must never reach.
fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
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

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    let segs = ip.segments();
    // Deprecated IPv4-compatible `::/96` (also covers `::` and `::1`).
    if segs[..6] == [0, 0, 0, 0, 0, 0] {
        return true;
    }
    // SIIT IPv4-translated `::ffff:0:0/96`.
    if segs[..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // 6to4 `2002::/16`.
    if segs[0] == 0x2002 {
        return true;
    }
    // Teredo `2001::/32`.
    if segs[0] == 0x2001 && segs[1] == 0 {
        return true;
    }
    // NAT64 well-known `64:ff9b::/96` and local-use `64:ff9b:1::/48`.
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

pub(crate) fn is_valid_forge_host(host: &str) -> bool {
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

/// A host a person may type for a forge API: a plain host name, with a port when
/// the server is not on 443.
fn is_valid_forge_authority(authority: &str) -> bool {
    match authority.split_once(':') {
        Some((host, port)) => {
            is_valid_forge_host(host)
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port != 0)
        }
        None => is_valid_forge_host(authority),
    }
}

/// The rules a note meets before it leaves the machine: the same size, control
/// character and bidi limits as a GitHub comment, and no credential in it.
pub(crate) fn validate_forge_note_body(body: &str) -> Result<(), CommandError> {
    if body.trim().is_empty() {
        return Err(CommandError::from("The note is empty"));
    }
    validate_gh_body("Note", body)?;
    if dc_redact::contains_secret(body) {
        return Err(CommandError::from(
            "The note looks like it contains a password or token, so it was not posted. Remove it and post again.",
        ));
    }
    Ok(())
}

/// Canonical `(program, noun, host, project)` for policy-gate argv lines after
/// validating `repo` through the provider's endpoint builder.
fn forge_gate_target(
    repo: &ForgeRepoRef,
) -> Result<(&'static str, &'static str, &str, String), CommandError> {
    let (program, noun, project) = match repo.kind {
        ForgeKind::GitLab => {
            gitlab::GitLabProvider::project_endpoint(repo, "merge_requests")?;
            ("glab", "mr", repo.full_path.clone())
        }
        ForgeKind::Bitbucket => {
            bitbucket::BitbucketProvider::repo_endpoint(repo, "pullrequests")?;
            ("bitbucket", "pr", format!("{}/{}", repo.owner, repo.name))
        }
        ForgeKind::GitHub => {
            return Err(CommandError::plain(
                "Use GitHub CLI actions for GitHub pull requests.",
            ))
        }
    };
    let host = match repo.kind {
        // Every Bitbucket request goes to the one API host, whatever was typed.
        ForgeKind::Bitbucket => "bitbucket.org",
        _ => repo.host.as_str(),
    };
    Ok((program, noun, host, project))
}

/// The line the policy gate judges for a note. Waylode posts it over HTTPS
/// itself; the line names the same write the way a forge CLI would, with the
/// host and project the request goes to.
pub(crate) fn forge_post_note_argv(
    repo: &ForgeRepoRef,
    pr_number: u64,
) -> Result<Vec<String>, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from(
            "The pull or merge request number must be greater than zero",
        ));
    }
    let (program, noun, host, project) = forge_gate_target(repo)?;
    let verb = match repo.kind {
        ForgeKind::GitLab => "note",
        ForgeKind::Bitbucket => "comment",
        ForgeKind::GitHub => unreachable!(),
    };
    Ok(vec![
        program.to_string(),
        noun.to_string(),
        verb.to_string(),
        pr_number.to_string(),
        "--repo".to_string(),
        format!("{host}/{project}"),
    ])
}

/// Policy-gate argv for creating a pull/merge request on a non-GitHub forge.
pub(crate) fn forge_create_pr_argv(
    repo: &ForgeRepoRef,
    source_branch: &str,
    target_branch: &str,
) -> Result<Vec<String>, CommandError> {
    let (program, noun, host, project) = forge_gate_target(repo)?;
    Ok(vec![
        program.to_string(),
        noun.to_string(),
        "create".to_string(),
        "--source-branch".to_string(),
        source_branch.to_string(),
        "--target-branch".to_string(),
        target_branch.to_string(),
        "--repo".to_string(),
        format!("{host}/{project}"),
    ])
}

/// Policy-gate argv for approving a pull/merge request on a non-GitHub forge.
pub(crate) fn forge_approve_pr_argv(
    repo: &ForgeRepoRef,
    pr_number: u64,
) -> Result<Vec<String>, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from(
            "The pull or merge request number must be greater than zero",
        ));
    }
    let (program, noun, host, project) = forge_gate_target(repo)?;
    Ok(vec![
        program.to_string(),
        noun.to_string(),
        "approve".to_string(),
        pr_number.to_string(),
        "--repo".to_string(),
        format!("{host}/{project}"),
    ])
}

/// Policy-gate argv for merging a pull/merge request on a non-GitHub forge.
pub(crate) fn forge_merge_pr_argv(
    repo: &ForgeRepoRef,
    pr_number: u64,
) -> Result<Vec<String>, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from(
            "The pull or merge request number must be greater than zero",
        ));
    }
    let (program, noun, host, project) = forge_gate_target(repo)?;
    Ok(vec![
        program.to_string(),
        noun.to_string(),
        "merge".to_string(),
        pr_number.to_string(),
        "--repo".to_string(),
        format!("{host}/{project}"),
    ])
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
    env_token(env_vars)
}

/// The first of `env_vars` that holds a usable token.
fn env_token(env_vars: &[&str]) -> Option<Zeroizing<String>> {
    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            if let Ok(clean) = validate_forge_token(&val) {
                return Some(Zeroizing::new(clean.to_string()));
            }
        }
    }
    None
}

/// Bounded HTTP response returned by the forge transport seam.
/// Exposed hidden from public docs so integration tests can replay recorded
/// REST v4 payloads with zero network access.
#[doc(hidden)]
pub struct ForgeHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Pagination header `X-Next-Page` (GitLab REST v4), empty strings normalized to `None`.
    pub next_page: Option<String>,
    /// Pagination header `X-Total` (GitLab REST v4), when present and numeric.
    pub total_count: Option<u64>,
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
        let next_page = resp
            .headers()
            .get("x-next-page")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        let total_count = resp
            .headers()
            .get("x-total")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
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
            body: buf,
            next_page,
            total_count,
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

/// The forge HTTP client: no redirects, no proxy, bounded timeouts, and the shared rustls
/// config. A TLS config reqwest cannot use is an error here, not a silent fallback.
fn forge_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::tls::client_config()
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
    /// accepts the shared rustls config; a rustls version reqwest does not share would be
    /// refused at build time, which this catches.
    #[test]
    fn the_forge_client_builds_on_the_shared_rustls_config() {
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

    fn repo_ref(kind: ForgeKind, host: &str, full_path: &str) -> ForgeRepoRef {
        let (owner, name) = full_path.rsplit_once('/').unwrap_or((full_path, full_path));
        ForgeRepoRef {
            kind,
            host: host.to_string(),
            owner: owner.to_string(),
            name: name.to_string(),
            full_path: full_path.to_string(),
        }
    }

    /// A forge that always answers with one issue and one pipeline, and says
    /// whether it holds more of each.
    struct OnePage {
        more_issues: bool,
        more_pipelines: bool,
    }

    impl ForgeProvider for OnePage {
        fn kind(&self) -> ForgeKind {
            ForgeKind::GitLab
        }
        fn capabilities(&self) -> ForgeCapabilities {
            ForgeCapabilities::gitlab()
        }
        fn list_pull_requests(
            &self,
            _repo: &ForgeRepoRef,
            _state: PrState,
            _cursor: Option<&str>,
            _page_size: usize,
        ) -> Result<ForgePullRequestPage, CommandError> {
            Err("no answer".into())
        }
        fn list_pipelines(&self, _repo: &ForgeRepoRef) -> ForgeListing<ForgePipelineRun> {
            let body = br#"[{"id":1,"status":"success","ref":"main","sha":"abc","web_url":"","created_at":"","updated_at":""}]"#;
            Ok((gitlab::parse_gitlab_pipelines(body)?, self.more_pipelines))
        }
        fn list_issues(&self, _repo: &ForgeRepoRef) -> ForgeListing<ForgeIssue> {
            let body = br#"[{"iid":1,"title":"t","state":"opened","web_url":"","labels":[],"updated_at":""}]"#;
            Ok((gitlab::parse_gitlab_issues(body)?, self.more_issues))
        }
        fn post_note(
            &self,
            _repo: &ForgeRepoRef,
            _pr_number: u64,
            _body: &str,
        ) -> Result<ForgeNoteReceipt, CommandError> {
            Err("read only".into())
        }
    }

    /// Regression: both flags were a constant `false`, so a first page of 30
    /// issues or 20 pipelines read as every one there was.
    #[test]
    fn a_cut_issue_or_pipeline_listing_is_reported_as_cut() {
        let repo = repo_ref(ForgeKind::GitLab, "gitlab.com", "group/app");
        for (more_issues, more_pipelines) in [(true, false), (false, true), (false, false)] {
            let provider = OnePage {
                more_issues,
                more_pipelines,
            };
            let context = forge_context(&provider, &repo);
            assert_eq!(context.issues.len(), 1);
            assert_eq!(context.workflow_runs.len(), 1);
            assert_eq!(context.issues_truncated, more_issues);
            assert_eq!(context.runs_truncated, more_pipelines);
        }
    }

    /// The gate judges the host and project the request goes to, and a target
    /// that would send it elsewhere never reaches the gate.
    #[test]
    fn a_note_is_judged_by_the_target_it_goes_to() {
        let gitlab = repo_ref(
            ForgeKind::GitLab,
            "gitlab.corp.example:8443",
            "acme/core/app",
        );
        assert_eq!(
            forge_post_note_argv(&gitlab, 42).unwrap(),
            [
                "glab",
                "mr",
                "note",
                "42",
                "--repo",
                "gitlab.corp.example:8443/acme/core/app"
            ]
        );
        assert!(forge_post_note_argv(&gitlab, 0).is_err());
        // The request goes to api.bitbucket.org whatever host was typed.
        let bitbucket = repo_ref(ForgeKind::Bitbucket, "example.com", "acme/app");
        assert_eq!(
            forge_post_note_argv(&bitbucket, 7).unwrap(),
            [
                "bitbucket",
                "pr",
                "comment",
                "7",
                "--repo",
                "bitbucket.org/acme/app"
            ]
        );
        let github = repo_ref(ForgeKind::GitHub, "github.com", "acme/app");
        assert!(forge_post_note_argv(&github, 42).is_err());
        for host in [
            "evil.example/x.gitlab.com",
            "user@gitlab.com",
            "gitlab.com:0",
            "gitlab.com:+443",
            "gitlab.com?x=",
            "-gitlab.com",
            "",
        ] {
            let bad = repo_ref(ForgeKind::GitLab, host, "acme/app");
            assert!(forge_post_note_argv(&bad, 42).is_err(), "{host}");
        }
    }

    #[test]
    fn a_note_with_unsafe_text_is_refused_before_it_is_posted() {
        assert!(validate_forge_note_body("LGTM!\n\tReady to merge.").is_ok());
        assert!(validate_forge_note_body("the `token = parse(input)` line is fine").is_ok());
        for body in ["", " \n ", "nul\0", "bell\u{7}", "sneaky\u{202E}text"] {
            assert!(validate_forge_note_body(body).is_err(), "{body:?}");
        }
        assert!(validate_forge_note_body(&"a".repeat(64 * 1024 + 1)).is_err());
        let fake = concat!("ghp", "_", "1234567890abcdefghijklmnopqrstuvwxyz");
        let refused = validate_forge_note_body(&format!("use {fake} here"));
        assert!(refused.is_err(), "a token must not be posted");
    }

    #[test]
    fn an_ssh_host_alias_is_classified_by_the_host_it_names() {
        let resolve = |host: &str| match host {
            "github_work" => Some("github.com".to_string()),
            "gitlab.com-work" | "gl" => Some("gitlab.com".to_string()),
            "bb" => Some("bitbucket.org".to_string()),
            "gitlab.acme.org" => Some("gitlab.other.example".to_string()),
            _ => None,
        };
        let classify = |url: &str| {
            classify_remote_url_with(url, &[], &resolve).map(|repo| (repo.kind, repo.html_url()))
        };
        for (url, kind, web) in [
            (
                "git@github_work:acme/x.git",
                ForgeKind::GitHub,
                "https://github.com/acme/x",
            ),
            (
                "git@gitlab.com-work:acme/team/x.git",
                ForgeKind::GitLab,
                "https://gitlab.com/acme/team/x",
            ),
            (
                "ssh://git@gl:22/acme/x",
                ForgeKind::GitLab,
                "https://gitlab.com/acme/x",
            ),
            (
                "git@bb:acme/x.git",
                ForgeKind::Bitbucket,
                "https://bitbucket.org/acme/x",
            ),
            // Recognized as written, and the alias does not name a hosted service.
            (
                "git@gitlab.acme.org:acme/x.git",
                ForgeKind::GitLab,
                "https://gitlab.acme.org/acme/x",
            ),
        ] {
            assert_eq!(classify(url), Some((kind, web.to_string())), "{url}");
        }
        assert_eq!(classify("https://gl/acme/x.git"), None);
        assert_eq!(classify("git@unknown:acme/x.git"), None);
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

    /// Only the bare branch name is sent, so a branch that is on a fork would
    /// open from whatever the project has under that name.
    #[test]
    fn a_head_branch_pushed_to_another_project_is_refused() {
        use crate::test_support::git_in;

        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        let path = repo.to_string_lossy().to_string();
        for (name, url) in [
            ("origin", "https://gitlab.com/acme/app.git"),
            ("same", "git@gitlab.com:Acme/App.git"),
            ("fork", "https://gitlab.com/me/app.git"),
            ("split", "https://gitlab.com/acme/app.git"),
        ] {
            git_in(repo, &["remote", "add", name, url]);
        }
        git_in(
            repo,
            &[
                "remote",
                "set-url",
                "--push",
                "split",
                "https://gitlab.com/me/app.git",
            ],
        );
        git_in(repo, &["commit", "--allow-empty", "-m", "base"]);
        git_in(repo, &["update-ref", "refs/remotes/origin/feat", "HEAD"]);
        git_in(repo, &["commit", "--allow-empty", "-m", "newer"]);
        git_in(repo, &["branch", "feat"]);

        let named =
            pick_forge_remote("origin\thttps://gitlab.com/acme/app.git (fetch)\n", &[]).unwrap();
        let judge = |head_remote: Option<&str>| {
            ensure_head_in_project(&path, &named, "feat", head_remote)
                .map_err(CommandError::into_message)
        };

        judge(Some("origin")).expect("the project itself");
        judge(Some("same")).expect("the same project under another name");
        for elsewhere in ["fork", "split", "gone"] {
            let refused = judge(Some(elsewhere)).unwrap_err();
            assert!(
                refused.contains(&format!("on the remote `{elsewhere}`")),
                "{refused}"
            );
        }

        // Without a remote in the request, git's configuration says where it is.
        judge(None).expect("nothing says the branch is elsewhere");
        git_in(repo, &["config", "branch.feat.remote", "fork"]);
        git_in(repo, &["config", "branch.feat.merge", "refs/heads/feat"]);
        judge(None).expect("seen on the project only");
        git_in(repo, &["update-ref", "refs/remotes/fork/feat", "feat"]);
        let refused = judge(None).unwrap_err();
        assert!(refused.contains("on the remote `fork`"), "{refused}");
        git_in(repo, &["update-ref", "refs/remotes/origin/feat", "feat"]);
        judge(None).expect("the project has the same commit");
    }

    #[test]
    fn ssrf_validator_rejects_http_private_loopback_and_metadata_hosts() {
        assert!(validate_https_api_base("https://gitlab.com/api/v4").is_ok());
        assert!(validate_https_api_base("http://gitlab.com/api/v4").is_err());
        assert!(validate_https_api_base("https://127.0.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_api_base("https://10.0.0.5/api/v4").is_err());
        assert!(validate_https_api_base("https://localhost/api/v4").is_err());
        for refused in [
            "https://localhost.:443/api/v4",
            "https://metadata.google.internal./latest",
            "https://[::ffff:127.0.0.1]/api/v4",
            "https://[64:ff9b::127.0.0.1]/api/v4",
            "https://[2002:7f00:1::]/api/v4",
            "https://[2001::1]/api/v4",
            "https://0.1.2.3/api/v4",
        ] {
            assert!(validate_https_api_base(refused).is_err(), "{refused}");
        }
        for allowed in [
            "https://[2606:4700:4700::1111]/api/v4",
            "https://gitlab.corp.internal/api/v4",
        ] {
            assert!(validate_https_api_base(allowed).is_ok(), "{allowed}");
        }
        assert!(validate_https_api_base("https://[::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://user:pass@gitlab.com/api/v4").is_err());
    }
}
