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
use crate::engine::process::capture_command;
use crate::github::{outcome, GitHubContext, IssueInfo, PullRequestInfo, WorkflowRunInfo};
use crate::ipc_error::CommandError;
use http::{header, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use url::Url;
use zeroize::Zeroizing;

/// Hard response cap for forge and tracker JSON API calls (512 KiB).
pub(crate) const MAX_FORGE_RESPONSE_BYTES: usize = 512 * 1024;
/// Request timeout for forge/tracker API calls.
pub(crate) const FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const FORGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard timeout for non-connecting `ssh -G` host alias resolution.
const SSH_CONFIG_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SSH_ALIAS_CACHE_ENTRIES: usize = 512;
const MAX_TOKEN_LEN: usize = 512;
const MAX_COMPONENT_LEN: usize = 100;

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
    /// Optional custom HTTPS port (omitted for default 443 and non-HTTPS remotes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Organization/owner or GitLab namespace path (e.g. `org/team`).
    pub owner: String,
    /// Repository slug (final path segment).
    pub name: String,
    /// Full repository path (`owner/name` or `group/subgroup/name`).
    pub full_path: String,
}

impl ForgeRepoRef {
    /// Host authority (`host` or `host:port` when a custom HTTPS port is configured).
    pub fn host_authority(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn html_url(&self) -> String {
        format!("https://{}/{}", self.host_authority(), self.full_path)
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

/// Explicit self-hosted forge host overrides loaded from environment variables:
/// `WAYLODE_GITHUB_HOSTS`, `WAYLODE_GITLAB_HOSTS`, and `WAYLODE_BITBUCKET_HOSTS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgeHostOverrides {
    pub github: Vec<String>,
    pub gitlab: Vec<String>,
    pub bitbucket: Vec<String>,
}

impl ForgeHostOverrides {
    /// Loads validated host overrides from `WAYLODE_GITHUB_HOSTS`, `WAYLODE_GITLAB_HOSTS`,
    /// and `WAYLODE_BITBUCKET_HOSTS`.
    pub fn from_env() -> Self {
        Self {
            github: configured_self_hosted_github_hosts(),
            gitlab: configured_self_hosted_gitlab_hosts(),
            bitbucket: configured_self_hosted_bitbucket_hosts(),
        }
    }
}

/// Host-agnostic parsed Git remote URL shared by both GitHub and multi-forge discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedRemoteUrl {
    pub host: String,
    pub port: Option<u16>,
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteScheme {
    SshScp,
    Ssh,
    Git,
    Https,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SshAliasCacheKey {
    config_path: Option<PathBuf>,
    config_mtime: Option<SystemTime>,
    alias: String,
}

static SSH_ALIAS_CACHE: OnceLock<Mutex<HashMap<SshAliasCacheKey, Option<String>>>> =
    OnceLock::new();

fn ssh_alias_cache() -> &'static Mutex<HashMap<SshAliasCacheKey, Option<String>>> {
    SSH_ALIAS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn default_ssh_config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let path = PathBuf::from(home).join(".ssh").join("config");
    path.is_file().then_some(path)
}

/// Extracts the resolved `hostname` directive from `ssh -G` stdout, validating it
/// against [`is_valid_forge_host`].
pub(crate) fn parse_ssh_g_hostname(stdout: &[u8]) -> Option<String> {
    for line in String::from_utf8_lossy(stdout).lines() {
        let Some((key, value)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if key.eq_ignore_ascii_case("hostname") {
            let resolved = value.trim().to_ascii_lowercase();
            if is_valid_forge_host(&resolved) {
                return Some(resolved);
            }
            return None;
        }
    }
    None
}

fn resolve_ssh_hostname_uncached(
    ssh_program: &str,
    config_path: Option<&Path>,
    alias: &str,
    timeout: Duration,
) -> Option<String> {
    if !is_valid_ssh_alias(alias) {
        return None;
    }
    let config_str = config_path.and_then(Path::to_str);
    let mut args: Vec<&str> = Vec::with_capacity(5);
    if let Some(cfg) = config_str {
        args.push("-F");
        args.push(cfg);
    }
    args.push("-G");
    args.push("--");
    args.push(alias);

    let output = capture_command(ssh_program, &args, None, timeout, &[]).ok()?;
    if !output.success {
        return None;
    }
    parse_ssh_g_hostname(&output.stdout)
}

fn resolve_ssh_hostname_cached(
    ssh_program: &str,
    config_path: Option<&Path>,
    alias: &str,
    timeout: Duration,
) -> Option<String> {
    let trimmed = alias.trim();
    if !is_valid_ssh_alias(trimmed) {
        return None;
    }
    let config_mtime = config_path.and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
    let key = SshAliasCacheKey {
        config_path: config_path.map(Path::to_path_buf),
        config_mtime,
        alias: trimmed.to_ascii_lowercase(),
    };
    {
        let cache = ssh_alias_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = cache.get(&key) {
            return cached.clone();
        }
    }
    let resolved = resolve_ssh_hostname_uncached(ssh_program, config_path, trimmed, timeout);
    let mut cache = ssh_alias_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= MAX_SSH_ALIAS_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, resolved.clone());
    resolved
}

/// Resolves an SSH host alias via non-connecting `ssh -G -- <alias>`, caching results
/// in memory by alias and `~/.ssh/config` modification time. Returns `None` when `ssh`
/// is unavailable, times out, or fails so callers fall back to the raw host token.
pub(crate) fn resolve_ssh_hostname(alias: &str) -> Option<String> {
    let config_path = default_ssh_config_path();
    resolve_ssh_hostname_cached(
        "ssh",
        config_path.as_deref(),
        alias,
        SSH_CONFIG_RESOLVE_TIMEOUT,
    )
}

fn parse_valid_port(port_str: &str) -> Option<u16> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = port_str.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

fn canonicalize_forge_host(host: &str) -> String {
    if host.eq_ignore_ascii_case("ssh.github.com") {
        "github.com".to_string()
    } else {
        host.to_ascii_lowercase()
    }
}

/// Shared host-agnostic Git remote URL parser with an injectable SSH alias resolver.
///
/// Supports SCP-style SSH (`git@host:path`, `user@host:path`), `ssh://`, `git://`,
/// `https://` (with optional custom port), and `http://`. Strips embedded credentials
/// and `.git` suffixes safely, rejects malformed colons, dot-segments, leading dashes,
/// whitespace, and control characters.
pub(crate) fn parse_remote_url_with_ssh_resolver<F>(
    url: &str,
    resolve_ssh: F,
) -> Option<ParsedRemoteUrl>
where
    F: Fn(&str) -> Option<String>,
{
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (scheme, raw_host, raw_path) = if let Some(rest) = trimmed.strip_prefix("git@") {
        let (h, p) = rest.split_once(':')?;
        (RemoteScheme::SshScp, h, p)
    } else if !trimmed.contains("://") && trimmed.contains('@') && trimmed.contains(':') {
        let (_, after_at) = trimmed.split_once('@')?;
        let (h, p) = after_at.split_once(':')?;
        (RemoteScheme::SshScp, h, p)
    } else {
        const SCHEMES: [(&str, RemoteScheme); 4] = [
            ("ssh://", RemoteScheme::Ssh),
            ("git://", RemoteScheme::Git),
            ("https://", RemoteScheme::Https),
            ("http://", RemoteScheme::Http),
        ];
        let lower = trimmed.to_ascii_lowercase();
        let mut matched = None;
        for (prefix, scheme) in SCHEMES {
            if lower.starts_with(prefix) {
                let rem = trimmed[prefix.len()..].trim();
                let (h, p) = rem.split_once('/')?;
                matched = Some((scheme, h, p));
                break;
            }
        }
        matched?
    };

    // Strip any embedded userinfo (`user:pass@` or `git@`) so credentials never leak
    // into `host`, `html_url()`, or CLI flags.
    let host_and_port = raw_host
        .rsplit_once('@')
        .map_or(raw_host, |(_, h)| h)
        .trim();
    if host_and_port
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    let (raw_host_token, port) = match scheme {
        RemoteScheme::Https => {
            if let Some((h, port_str)) = host_and_port.split_once(':') {
                let parsed_port = parse_valid_port(port_str)?;
                (h.trim(), (parsed_port != 443).then_some(parsed_port))
            } else {
                (host_and_port, None)
            }
        }
        RemoteScheme::Ssh | RemoteScheme::Git => {
            if let Some((h, port_str)) = host_and_port.split_once(':') {
                let _ = parse_valid_port(port_str)?;
                (h.trim(), None)
            } else {
                (host_and_port, None)
            }
        }
        RemoteScheme::Http | RemoteScheme::SshScp => (host_and_port, None),
    };

    let resolved_host = if matches!(scheme, RemoteScheme::SshScp | RemoteScheme::Ssh) {
        if !is_valid_ssh_alias(raw_host_token) {
            return None;
        }
        match resolve_ssh(raw_host_token) {
            Some(resolved) if is_valid_forge_host(&resolved) => resolved,
            _ => {
                if !is_valid_forge_host(raw_host_token) {
                    return None;
                }
                raw_host_token.to_string()
            }
        }
    } else {
        if !is_valid_forge_host(raw_host_token) {
            return None;
        }
        raw_host_token.to_string()
    };

    let canonical_host = canonicalize_forge_host(&resolved_host);

    let clean_path = raw_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    let clean_path = crate::fs_entry::strip_suffix_ascii_ci(clean_path, ".git")
        .unwrap_or(clean_path)
        .trim_end_matches('/');

    let segments: Vec<String> = clean_path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if segments.len() < 2 {
        return None;
    }
    if !segments.iter().all(|seg| is_valid_forge_segment(seg)) {
        return None;
    }

    Some(ParsedRemoteUrl {
        host: canonical_host,
        port,
        segments,
    })
}

/// Parses a Git remote URL using the cached `ssh -G` host alias resolver.
pub(crate) fn parse_remote_url(url: &str) -> Option<ParsedRemoteUrl> {
    parse_remote_url_with_ssh_resolver(url, resolve_ssh_hostname)
}

fn is_builtin_github_host(h: &str) -> bool {
    h == "github.com" || h.ends_with(".github.com") || h.ends_with(".ghe.com")
}

/// True for hosts GitHub serves (`github.com`, `*.github.com`, `*.ghe.com`) plus any
/// explicitly configured self-hosted GitHub Enterprise Server hosts.
pub fn is_github_host_with_overrides(host: &str, self_hosted_github_hosts: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    is_builtin_github_host(&h)
        || self_hosted_github_hosts
            .iter()
            .any(|configured| configured.trim().eq_ignore_ascii_case(&h))
}

/// True for built-in GitHub hosts and hosts configured in `WAYLODE_GITHUB_HOSTS`.
pub fn is_github_host(host: &str) -> bool {
    let extra = configured_self_hosted_github_hosts();
    is_github_host_with_overrides(host, &extra)
}

/// Classifies a hostname into a [`ForgeKind`] using explicit host overrides for
/// GitHub, GitLab, and Bitbucket.
pub fn classify_forge_host_with_overrides(
    host: &str,
    overrides: &ForgeHostOverrides,
) -> Option<ForgeKind> {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    if is_github_host_with_overrides(&h, &overrides.github) {
        return Some(ForgeKind::GitHub);
    }
    if h == "gitlab.com"
        || h.ends_with(".gitlab.com")
        || h.starts_with("gitlab.")
        || overrides
            .gitlab
            .iter()
            .any(|configured| configured.trim().eq_ignore_ascii_case(&h))
    {
        return Some(ForgeKind::GitLab);
    }
    if h == "bitbucket.org"
        || h.ends_with(".bitbucket.org")
        || overrides
            .bitbucket
            .iter()
            .any(|configured| configured.trim().eq_ignore_ascii_case(&h))
    {
        return Some(ForgeKind::Bitbucket);
    }
    None
}

/// Classifies a hostname into a [`ForgeKind`], supporting GitHub, GitLab (including
/// `gitlab.*` and explicitly configured self-hosted GitLab domains), and Bitbucket,
/// as well as `WAYLODE_GITHUB_HOSTS` and `WAYLODE_BITBUCKET_HOSTS`.
pub fn classify_forge_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeKind> {
    let overrides = ForgeHostOverrides {
        github: configured_self_hosted_github_hosts(),
        gitlab: self_hosted_gitlab_hosts.to_vec(),
        bitbucket: configured_self_hosted_bitbucket_hosts(),
    };
    classify_forge_host_with_overrides(host, &overrides)
}

/// Parses and classifies a Git remote URL into a [`ForgeRepoRef`] using explicit
/// [`ForgeHostOverrides`] and an injectable SSH alias resolver.
pub(crate) fn classify_remote_url_with_options<F>(
    url: &str,
    overrides: &ForgeHostOverrides,
    resolve_ssh: F,
) -> Option<ForgeRepoRef>
where
    F: Fn(&str) -> Option<String>,
{
    let parsed = parse_remote_url_with_ssh_resolver(url, resolve_ssh)?;
    let kind = classify_forge_host_with_overrides(&parsed.host, overrides)?;

    if kind != ForgeKind::GitLab && parsed.segments.len() != 2 {
        return None;
    }

    let (name, owner_segments) = parsed.segments.split_last()?;
    let name = name.clone();
    let owner = owner_segments.join("/");
    let full_path = parsed.segments.join("/");

    Some(ForgeRepoRef {
        kind,
        host: parsed.host,
        port: parsed.port,
        owner,
        name,
        full_path,
    })
}

/// Parses and classifies a Git remote URL using explicit [`ForgeHostOverrides`] and the
/// cached `ssh -G` host alias resolver.
pub fn classify_remote_url_with_overrides(
    url: &str,
    overrides: &ForgeHostOverrides,
) -> Option<ForgeRepoRef> {
    classify_remote_url_with_options(url, overrides, resolve_ssh_hostname)
}

/// Parses and classifies a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`)
/// into a [`ForgeRepoRef`]. Strips embedded credentials and `.git` suffix safely.
pub fn classify_remote_url(url: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeRepoRef> {
    let overrides = ForgeHostOverrides {
        github: configured_self_hosted_github_hosts(),
        gitlab: self_hosted_gitlab_hosts.to_vec(),
        bitbucket: configured_self_hosted_bitbucket_hosts(),
    };
    classify_remote_url_with_overrides(url, &overrides)
}

/// Selects the primary trusted forge remote from `git remote -v` output, honoring an
/// optional preferred remote name (from `git config --local waylode.remote`) before
/// falling back to `origin` and then the first valid fetch remote.
pub fn pick_forge_remote_with_options(
    remote_v_output: &str,
    overrides: &ForgeHostOverrides,
    preferred_remote: Option<&str>,
) -> Option<NamedForgeRemote> {
    pick_forge_remote_with_resolver(
        remote_v_output,
        overrides,
        preferred_remote,
        resolve_ssh_hostname,
    )
}

pub(crate) fn pick_forge_remote_with_resolver<F>(
    remote_v_output: &str,
    overrides: &ForgeHostOverrides,
    preferred_remote: Option<&str>,
    resolve_ssh: F,
) -> Option<NamedForgeRemote>
where
    F: Fn(&str) -> Option<String> + Copy,
{
    let preferred_name = preferred_remote.map(str::trim).filter(|s| !s.is_empty());
    let mut preferred: Option<NamedForgeRemote> = None;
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
        if let Some(repo) = classify_remote_url_with_options(url, overrides, resolve_ssh) {
            let named = NamedForgeRemote {
                remote_name: name.to_string(),
                repo,
            };
            if preferred_name == Some(name) {
                preferred = Some(named);
                break;
            }
            if name == "origin" && origin.is_none() {
                origin = Some(named);
                if preferred_name.is_none() {
                    break;
                }
            } else if first.is_none() {
                first = Some(named);
            }
        }
    }

    preferred.or(origin).or(first)
}

/// Selects the primary trusted forge remote from `git remote -v` output.
pub fn pick_forge_remote(
    remote_v_output: &str,
    self_hosted_gitlab_hosts: &[String],
) -> Option<NamedForgeRemote> {
    let overrides = ForgeHostOverrides {
        github: configured_self_hosted_github_hosts(),
        gitlab: self_hosted_gitlab_hosts.to_vec(),
        bitbucket: configured_self_hosted_bitbucket_hosts(),
    };
    pick_forge_remote_with_options(remote_v_output, &overrides, None)
}

fn parse_configured_hosts(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && is_valid_forge_host(s))
        .collect()
}

fn configured_hosts_from_env(var_name: &str) -> Vec<String> {
    parse_configured_hosts(&std::env::var(var_name).unwrap_or_default())
}

/// Reads configured self-hosted GitHub Enterprise Server hosts from `WAYLODE_GITHUB_HOSTS` (comma-separated).
pub fn configured_self_hosted_github_hosts() -> Vec<String> {
    configured_hosts_from_env("WAYLODE_GITHUB_HOSTS")
}

/// Reads configured self-hosted GitLab hosts from `WAYLODE_GITLAB_HOSTS` (comma-separated).
pub fn configured_self_hosted_gitlab_hosts() -> Vec<String> {
    configured_hosts_from_env("WAYLODE_GITLAB_HOSTS")
}

/// Reads configured self-hosted Bitbucket hosts from `WAYLODE_BITBUCKET_HOSTS` (comma-separated).
pub fn configured_self_hosted_bitbucket_hosts() -> Vec<String> {
    configured_hosts_from_env("WAYLODE_BITBUCKET_HOSTS")
}

/// Reads the repository-local preferred remote name from `git config --local waylode.remote`.
pub(crate) fn configured_preferred_remote(repo: &Path) -> Option<String> {
    git_text(repo, &["config", "--local", "--get", "waylode.remote"])
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Discovers the repository's configured Git forge remote (GitHub, GitLab, or Bitbucket).
pub fn discover_forge_remote(repo_path: &str) -> Result<Option<ForgeRepoRef>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let preferred = configured_preferred_remote(&repo);
    let overrides = ForgeHostOverrides::from_env();
    Ok(
        pick_forge_remote_with_options(&stdout, &overrides, preferred.as_deref())
            .map(|named| named.repo),
    )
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

fn is_valid_ssh_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= MAX_COMPONENT_LEN
        && !alias.starts_with('-')
        && !alias.starts_with('.')
        && !alias.contains(':')
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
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
        assert!(validate_https_api_base("https://git.corp.example:8443/api/v4").is_ok());
        assert!(validate_https_api_base("http://gitlab.com/api/v4").is_err());
        assert!(validate_https_api_base("https://127.0.0.1/api/v4").is_err());
        assert!(validate_https_api_base("https://127.0.0.1:8443/api/v4").is_err());
        assert!(validate_https_api_base("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_api_base("https://10.0.0.5/api/v4").is_err());
        assert!(validate_https_api_base("https://localhost/api/v4").is_err());
        assert!(validate_https_api_base("https://[::1]/api/v4").is_err());
        assert!(validate_https_api_base("https://user:pass@gitlab.com/api/v4").is_err());
    }

    #[test]
    fn parses_custom_https_ports_and_rejects_malformed_colons() {
        let overrides = ForgeHostOverrides {
            github: vec!["git.corp.example".to_string()],
            gitlab: vec!["gl.corp.example".to_string()],
            bitbucket: vec!["bb.corp.example".to_string()],
        };

        let ghes = classify_remote_url_with_options(
            "https://git.corp.example:8443/team/service.git",
            &overrides,
            |_| None,
        )
        .unwrap();
        assert_eq!(ghes.kind, ForgeKind::GitHub);
        assert_eq!(ghes.host, "git.corp.example");
        assert_eq!(ghes.port, Some(8443));
        assert_eq!(
            ghes.html_url(),
            "https://git.corp.example:8443/team/service"
        );

        let gl = classify_remote_url_with_options(
            "https://user:secret@gl.corp.example:9443/org/sub/repo.git",
            &overrides,
            |_| None,
        )
        .unwrap();
        assert_eq!(gl.kind, ForgeKind::GitLab);
        assert_eq!(gl.host, "gl.corp.example");
        assert_eq!(gl.port, Some(9443));
        assert_eq!(gl.html_url(), "https://gl.corp.example:9443/org/sub/repo");
        assert!(!gl.html_url().contains("secret"));

        // Default HTTPS port 443 normalizes to None.
        let default_port = classify_remote_url_with_options(
            "https://git.corp.example:443/team/service.git",
            &overrides,
            |_| None,
        )
        .unwrap();
        assert_eq!(default_port.port, None);
        assert_eq!(
            default_port.html_url(),
            "https://git.corp.example/team/service"
        );

        // Malformed colons, port 0, overflow, http custom ports, and control chars are rejected.
        for bad in [
            "https://git.corp.example:/team/service.git",
            "https://git.corp.example:0/team/service.git",
            "https://git.corp.example:70000/team/service.git",
            "https://git.corp.example:abc/team/service.git",
            "https://git.corp.example:8443:9000/team/service.git",
            "http://git.corp.example:8080/team/service.git",
            "https://git.corp.example:8443/team/ser\x07vice.git",
        ] {
            assert!(
                classify_remote_url_with_options(bad, &overrides, |_| None).is_none(),
                "malformed remote {bad} must be rejected"
            );
        }
    }

    #[test]
    fn resolves_ssh_aliases_including_ssh_github_com_and_falls_back_when_unavailable() {
        let overrides = ForgeHostOverrides {
            github: vec!["ghes.corp.example".to_string()],
            gitlab: vec!["gl.corp.example".to_string()],
            bitbucket: vec!["bb.corp.example".to_string()],
        };

        let resolver = |alias: &str| match alias {
            "github-work" => Some("github.com".to_string()),
            "github-443" => Some("ssh.github.com".to_string()),
            "ghes_alias" => Some("ghes.corp.example".to_string()),
            "bb-alias" => Some("bb.corp.example".to_string()),
            _ => None,
        };

        let work =
            classify_remote_url_with_options("git@github-work:org/repo.git", &overrides, resolver)
                .unwrap();
        assert_eq!(work.kind, ForgeKind::GitHub);
        assert_eq!(work.host, "github.com");
        assert_eq!(work.port, None);
        assert_eq!(work.full_path, "org/repo");

        let alt = classify_remote_url_with_options(
            "ssh://git@github-443:443/org/repo.git",
            &overrides,
            resolver,
        )
        .unwrap();
        assert_eq!(alt.kind, ForgeKind::GitHub);
        assert_eq!(alt.host, "github.com");
        assert_eq!(alt.port, None);

        let ghes = classify_remote_url_with_options(
            "git@ghes_alias:corp/service.git",
            &overrides,
            resolver,
        )
        .unwrap();
        assert_eq!(ghes.kind, ForgeKind::GitHub);
        assert_eq!(ghes.host, "ghes.corp.example");

        let bb =
            classify_remote_url_with_options("git@bb-alias:team/app.git", &overrides, resolver)
                .unwrap();
        assert_eq!(bb.kind, ForgeKind::Bitbucket);
        assert_eq!(bb.host, "bb.corp.example");

        // When ssh resolver returns None (unavailable/timeout), fall back to raw host.
        let fallback =
            classify_remote_url_with_options("git@github.com:org/repo.git", &overrides, |_| None)
                .unwrap();
        assert_eq!(fallback.kind, ForgeKind::GitHub);
        assert_eq!(fallback.host, "github.com");
    }

    #[test]
    fn parse_ssh_g_hostname_extracts_valid_host_and_rejects_hostile_values() {
        let stdout = b"user git\nhostname github.com\nport 22\n";
        assert_eq!(parse_ssh_g_hostname(stdout), Some("github.com".to_string()));

        let mixed = b"hostname SSH.GitHub.Com\n";
        assert_eq!(
            parse_ssh_g_hostname(mixed),
            Some("ssh.github.com".to_string())
        );

        assert_eq!(parse_ssh_g_hostname(b"hostname -evil.example\n"), None);
        assert_eq!(parse_ssh_g_hostname(b"hostname host:2222\n"), None);
        assert_eq!(parse_ssh_g_hostname(b"user git\nport 22\n"), None);
    }

    #[test]
    fn ssh_resolution_falls_back_when_binary_missing_or_times_out() {
        assert_eq!(
            resolve_ssh_hostname_uncached(
                "/nonexistent-waylode-ssh-binary",
                None,
                "github-work",
                Duration::from_millis(200),
            ),
            None
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let slow_ssh = dir.path().join("slow-ssh");
            std::fs::write(&slow_ssh, "#!/bin/sh\nsleep 5\n").unwrap();
            let mut perms = std::fs::metadata(&slow_ssh).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&slow_ssh, perms).unwrap();

            assert_eq!(
                resolve_ssh_hostname_uncached(
                    slow_ssh.to_str().unwrap(),
                    None,
                    "github-work",
                    Duration::from_millis(150),
                ),
                None
            );
        }
    }

    #[test]
    fn ssh_g_resolves_real_config_and_invalidates_cache_on_mtime_change() {
        // Only run the live `ssh -G` check when `ssh` is available on PATH.
        if capture_command("ssh", &["-V"], None, Duration::from_secs(2), &[]).is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        std::fs::write(
            &cfg,
            "Host github-work\n    HostName github.com\n    User git\n\nHost github-alt\n    HostName ssh.github.com\n    Port 443\n",
        )
        .unwrap();

        let resolved = resolve_ssh_hostname_cached(
            "ssh",
            Some(&cfg),
            "github-work",
            SSH_CONFIG_RESOLVE_TIMEOUT,
        );
        assert_eq!(resolved.as_deref(), Some("github.com"));

        let resolved_alt = resolve_ssh_hostname_cached(
            "ssh",
            Some(&cfg),
            "github-alt",
            SSH_CONFIG_RESOLVE_TIMEOUT,
        );
        assert_eq!(resolved_alt.as_deref(), Some("ssh.github.com"));

        // Rewrite config with a bumped mtime to confirm cache invalidation.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(
            &cfg,
            "Host github-work\n    HostName gitlab.com\n    User git\n",
        )
        .unwrap();
        let resolved_updated = resolve_ssh_hostname_cached(
            "ssh",
            Some(&cfg),
            "github-work",
            SSH_CONFIG_RESOLVE_TIMEOUT,
        );
        assert_eq!(resolved_updated.as_deref(), Some("gitlab.com"));
    }

    #[test]
    fn pick_forge_remote_honors_preferred_remote_before_origin_and_preserves_name() {
        let output = "\
origin\tgit@github-fork:me/waylode.git (fetch)
origin\tgit@github-fork:me/waylode.git (push)
upstream\tgit@github-work:canonical/waylode.git (fetch)
upstream\tgit@github-work:canonical/waylode.git (push)
";
        let overrides = ForgeHostOverrides::default();
        let resolver = |alias: &str| match alias {
            "github-fork" | "github-work" => Some("github.com".to_string()),
            _ => None,
        };

        // Preferred remote wins even when listed after origin, keeping remote_name intact.
        let picked =
            pick_forge_remote_with_resolver(output, &overrides, Some("upstream"), resolver)
                .unwrap();
        assert_eq!(picked.remote_name, "upstream");
        assert_eq!(picked.repo.host, "github.com");
        assert_eq!(picked.repo.full_path, "canonical/waylode");

        // Missing preferred remote falls back to origin.
        let fallback =
            pick_forge_remote_with_resolver(output, &overrides, Some("missing"), resolver).unwrap();
        assert_eq!(fallback.remote_name, "origin");
        assert_eq!(fallback.repo.full_path, "me/waylode");
    }

    #[test]
    fn discover_forge_remote_honors_local_waylode_remote_config() {
        let dir = crate::test_support::git_repo();
        let repo_path = dir.path().to_str().unwrap();
        crate::test_support::git_in(
            dir.path(),
            &["remote", "add", "origin", "https://github.com/fork/app.git"],
        );
        crate::test_support::git_in(
            dir.path(),
            &[
                "remote",
                "add",
                "upstream",
                "https://gitlab.com/canonical/group/app.git",
            ],
        );

        let default_picked = discover_forge_remote(repo_path).unwrap().unwrap();
        assert_eq!(default_picked.kind, ForgeKind::GitHub);
        assert_eq!(default_picked.full_path, "fork/app");

        crate::test_support::git_in(
            dir.path(),
            &["config", "--local", "waylode.remote", "upstream"],
        );
        let preferred = discover_forge_remote(repo_path).unwrap().unwrap();
        assert_eq!(preferred.kind, ForgeKind::GitLab);
        assert_eq!(preferred.full_path, "canonical/group/app");
    }

    #[test]
    fn host_override_list_validates_entries_and_classifies_all_forges() {
        let parsed = parse_configured_hosts(
            " GHES.Corp.Example , -flag.bad , .dot.bad , host:8443 , bb.corp.example ,  ",
        );
        assert_eq!(
            parsed,
            vec![
                "ghes.corp.example".to_string(),
                "bb.corp.example".to_string()
            ]
        );

        let overrides = ForgeHostOverrides {
            github: vec!["ghes.corp.example".to_string()],
            gitlab: vec!["gl.corp.example".to_string()],
            bitbucket: vec!["bb.corp.example".to_string()],
        };
        assert_eq!(
            classify_forge_host_with_overrides("GHES.CORP.EXAMPLE", &overrides),
            Some(ForgeKind::GitHub)
        );
        assert_eq!(
            classify_forge_host_with_overrides("gl.corp.example", &overrides),
            Some(ForgeKind::GitLab)
        );
        assert_eq!(
            classify_forge_host_with_overrides("bb.corp.example", &overrides),
            Some(ForgeKind::Bitbucket)
        );
        assert_eq!(
            classify_forge_host_with_overrides("unknown.corp.example", &overrides),
            None
        );
    }
}
