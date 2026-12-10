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
use crate::github::{
    is_github_host, outcome, GitHubContext, IssueInfo, PullRequestInfo, WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use http::{header, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use url::Url;
use zeroize::Zeroizing;

/// Hard response cap for forge and tracker JSON API calls (512 KiB).
pub(crate) const MAX_FORGE_RESPONSE_BYTES: usize = 512 * 1024;
/// Request timeout for forge/tracker API calls.
pub(crate) const FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const FORGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard timeout for non-connecting `ssh -G -- <alias>` resolution.
const SSH_CONFIG_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SSH_ALIAS_CACHE_ENTRIES: usize = 256;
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
    /// Optional non-default HTTPS port (e.g. `8443` for `https://git.corp.example:8443/org/repo`).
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
    /// Returns `host` or `host:port` when a non-443 custom HTTPS port is set.
    pub fn authority(&self) -> String {
        match self.port {
            Some(p) if p != 443 => format!("{}:{p}", self.host),
            _ => self.host.clone(),
        }
    }

    pub fn html_url(&self) -> String {
        format!("https://{}/{}", self.authority(), self.full_path)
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

/// One discovered fetch remote returned by [`list_forge_remotes`], including
/// unrecognized enterprise hosts so the UI can guide host-to-forge mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredRemote {
    pub name: String,
    pub fetch_url: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ForgeKind>,
    pub recognized: bool,
    pub is_active: bool,
    pub resolved_from_ssh_alias: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<ForgeRepoRef>,
    pub owner: String,
    pub repo_name: String,
    pub full_path: String,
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

/// Combined host-to-forge registry merging persisted UI mappings, built-in
/// cloud domains, and environment variable fallbacks (`WAYLODE_GITHUB_HOSTS`,
/// `WAYLODE_GITLAB_HOSTS`, `WAYLODE_BITBUCKET_HOSTS`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgeHostRegistry {
    /// UI-persisted mappings from `tool_config.rs` (highest precedence).
    pub ui_mappings: BTreeMap<String, ForgeKind>,
    /// Environment fallback mappings (lowest precedence, after built-ins).
    pub env_mappings: BTreeMap<String, ForgeKind>,
}

impl ForgeHostRegistry {
    /// Classifies a normalized hostname using precedence:
    /// UI mapping > built-in cloud/prefix rules > environment variable fallback.
    pub fn classify(&self, host: &str) -> Option<ForgeKind> {
        let h = host.trim().to_ascii_lowercase();
        if h.is_empty() {
            return None;
        }
        if let Some(&kind) = self.ui_mappings.get(&h) {
            return Some(kind);
        }
        if is_github_host(&h) {
            return Some(ForgeKind::GitHub);
        }
        if h == "gitlab.com" || h.ends_with(".gitlab.com") || h.starts_with("gitlab.") {
            return Some(ForgeKind::GitLab);
        }
        if h == "bitbucket.org" || h.ends_with(".bitbucket.org") {
            return Some(ForgeKind::Bitbucket);
        }
        self.env_mappings.get(&h).copied()
    }

    /// Builds a registry from a legacy list of self-hosted GitLab hosts.
    pub fn from_gitlab_hosts(self_hosted_gitlab_hosts: &[String]) -> Self {
        let mut env_mappings = BTreeMap::new();
        for host in self_hosted_gitlab_hosts {
            let h = host.trim().to_ascii_lowercase();
            if is_valid_forge_host(&h) {
                env_mappings.insert(h, ForgeKind::GitLab);
            }
        }
        Self {
            ui_mappings: BTreeMap::new(),
            env_mappings,
        }
    }
}

fn parse_env_hosts(var_name: &str) -> Vec<String> {
    std::env::var(var_name)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| {
            !s.is_empty()
                && is_valid_forge_host(s)
                && validate_https_api_base(&format!("https://{s}")).is_ok()
        })
        .collect()
}

/// Reads persisted UI host mappings and environment variable fallbacks
/// (`WAYLODE_GITHUB_HOSTS`, `WAYLODE_GITLAB_HOSTS`, `WAYLODE_BITBUCKET_HOSTS`).
pub fn configured_forge_hosts() -> ForgeHostRegistry {
    let ui_mappings = crate::tool_config::enterprise_host_mappings();
    let mut env_mappings = BTreeMap::new();
    for host in parse_env_hosts("WAYLODE_GITHUB_HOSTS") {
        env_mappings.insert(host, ForgeKind::GitHub);
    }
    for host in parse_env_hosts("WAYLODE_GITLAB_HOSTS") {
        env_mappings.entry(host).or_insert(ForgeKind::GitLab);
    }
    for host in parse_env_hosts("WAYLODE_BITBUCKET_HOSTS") {
        env_mappings.entry(host).or_insert(ForgeKind::Bitbucket);
    }
    ForgeHostRegistry {
        ui_mappings,
        env_mappings,
    }
}

/// Classifies a hostname into a [`ForgeKind`], supporting GitHub, GitLab (including
/// `gitlab.*` and explicitly configured self-hosted GitLab domains), and Bitbucket.
pub fn classify_forge_host(host: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeKind> {
    ForgeHostRegistry::from_gitlab_hosts(self_hosted_gitlab_hosts).classify(host)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshConfigStamp {
    user_config: Option<(Option<SystemTime>, u64)>,
    system_config: Option<(Option<SystemTime>, u64)>,
}

fn file_stamp(path: &PathBuf) -> Option<(Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn ssh_config_stamp() -> SshConfigStamp {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let user_config = home.and_then(|h| file_stamp(&PathBuf::from(h).join(".ssh").join("config")));
    let system_config = file_stamp(&PathBuf::from("/etc/ssh/ssh_config"));
    SshConfigStamp {
        user_config,
        system_config,
    }
}

static SSH_ALIAS_CACHE: OnceLock<Mutex<HashMap<String, (SshConfigStamp, Option<String>)>>> =
    OnceLock::new();

fn ssh_alias_cache() -> &'static Mutex<HashMap<String, (SshConfigStamp, Option<String>)>> {
    SSH_ALIAS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Extracts the `hostname` value from `ssh -G` stdout.
pub fn parse_ssh_g_hostname(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some((key, value)) = trimmed.split_once(char::is_whitespace) {
            if key.eq_ignore_ascii_case("hostname") {
                let host = value.trim().to_ascii_lowercase();
                if is_valid_forge_host(&host) {
                    return Some(if host == "ssh.github.com" {
                        "github.com".to_string()
                    } else {
                        host
                    });
                }
                return None;
            }
        }
    }
    None
}

/// Resolves an SSH config host alias via non-connecting `ssh -G -- <alias>` with
/// a 2-second timeout, cached by lowercase alias and SSH config mtime.
///
/// Returns `Some(resolved_host)` only when `ssh -G` resolves `alias` to a
/// different valid hostname.
pub fn resolve_ssh_host_alias(alias: &str) -> Option<String> {
    let lower = alias.trim().to_ascii_lowercase();
    if !is_valid_forge_host(&lower) {
        return None;
    }
    // Built-in canonical cloud hosts never need an `ssh -G` fork.
    if matches!(
        lower.as_str(),
        "github.com" | "ssh.github.com" | "gitlab.com" | "bitbucket.org"
    ) {
        return None;
    }

    let stamp = ssh_config_stamp();
    {
        let cache = ssh_alias_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_stamp, cached_result)) = cache.get(&lower) {
            if *cached_stamp == stamp {
                return cached_result.clone();
            }
        }
    }

    let resolved = capture_command(
        "ssh",
        &["-G", "--", &lower],
        None,
        SSH_CONFIG_RESOLVE_TIMEOUT,
        &[],
    )
    .ok()
    .filter(|out| out.success)
    .and_then(|out| parse_ssh_g_hostname(&out.stdout_text()))
    .filter(|h| !h.eq_ignore_ascii_case(&lower));

    let mut cache = ssh_alias_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= MAX_SSH_ALIAS_CACHE_ENTRIES && !cache.contains_key(&lower) {
        cache.clear();
    }
    cache.insert(lower, (stamp, resolved.clone()));
    resolved
}

/// Unified parsed components of any supported Git remote URL before forge classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRemoteUrl {
    /// Canonical lowercase hostname (after SSH alias resolution if applicable).
    pub host: String,
    /// Preserved custom HTTPS port (normalized so `:443` is `None`).
    pub port: Option<u16>,
    /// True when the hostname was expanded from an `~/.ssh/config` alias.
    pub resolved_from_ssh_alias: bool,
    /// Validated repository path segments (at least 2 segments: `owner/.../name`).
    pub segments: Vec<String>,
    /// Sanitized display URL with any embedded userinfo credentials stripped.
    pub sanitized_url: String,
}

/// Parses a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`),
/// preserving custom HTTPS ports for self-hosted/enterprise hosts and optionally
/// resolving SSH config host aliases via bounded `ssh -G`.
pub fn parse_remote_url(url: &str, resolve_ssh_aliases: bool) -> Option<ParsedRemoteUrl> {
    parse_remote_url_with_resolver(url, resolve_ssh_aliases, resolve_ssh_host_alias)
}

pub(crate) fn parse_remote_url_with_resolver<F>(
    url: &str,
    resolve_ssh_aliases: bool,
    ssh_resolver: F,
) -> Option<ParsedRemoteUrl>
where
    F: Fn(&str) -> Option<String>,
{
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    #[derive(Clone, Copy)]
    enum SchemeMode {
        ScpSsh,
        SshUrl,
        GitUrl,
        Https,
        Http,
    }

    let (raw_host, raw_path, mode, scheme_prefix) = if let Some(rest) = trimmed.strip_prefix("git@")
    {
        let (h, p) = rest.split_once(':')?;
        (h, p, SchemeMode::ScpSsh, "git@")
    } else if !trimmed.contains("://") && trimmed.contains('@') && trimmed.contains(':') {
        let (_, after_at) = trimmed.split_once('@')?;
        let (h, p) = after_at.split_once(':')?;
        (h, p, SchemeMode::ScpSsh, "ssh://")
    } else {
        const SCHEMES: [(&str, SchemeMode); 4] = [
            ("ssh://", SchemeMode::SshUrl),
            ("git://", SchemeMode::GitUrl),
            ("https://", SchemeMode::Https),
            ("http://", SchemeMode::Http),
        ];
        let lower = trimmed.to_ascii_lowercase();
        let mut matched = None;
        for (scheme, m) in SCHEMES {
            if lower.starts_with(scheme) {
                let rem = trimmed[scheme.len()..].trim();
                let (h, p) = rem.split_once('/')?;
                matched = Some((h, p, m, scheme));
                break;
            }
        }
        matched?
    };

    let raw_host_no_userinfo = raw_host
        .rsplit_once('@')
        .map_or(raw_host, |(_, h)| h)
        .trim();

    let (host_str, port): (&str, Option<u16>) = match mode {
        SchemeMode::SshUrl | SchemeMode::GitUrl => {
            if let Some((h, port_str)) = raw_host_no_userinfo.split_once(':') {
                if !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit()) {
                    (h.trim(), None)
                } else {
                    (raw_host_no_userinfo, None)
                }
            } else {
                (raw_host_no_userinfo, None)
            }
        }
        SchemeMode::Https => {
            if let Some((h, port_str)) = raw_host_no_userinfo.split_once(':') {
                let parsed_port = port_str.parse::<u16>().ok().filter(|&p| p > 0)?;
                let clean_h = h.trim();
                // Non-443 ports on public GitHub cloud hosts are never plain GitHub.
                if parsed_port != 443 && is_github_host(clean_h) {
                    return None;
                }
                let normalized_port = if parsed_port == 443 {
                    None
                } else {
                    Some(parsed_port)
                };
                (clean_h, normalized_port)
            } else {
                (raw_host_no_userinfo, None)
            }
        }
        SchemeMode::ScpSsh | SchemeMode::Http => (raw_host_no_userinfo, None),
    };

    if !is_valid_forge_host(host_str) {
        return None;
    }

    let is_ssh = matches!(mode, SchemeMode::ScpSsh | SchemeMode::SshUrl);
    let mut resolved_from_ssh_alias = false;
    let effective_host = if is_ssh && resolve_ssh_aliases {
        if let Some(resolved) = ssh_resolver(host_str) {
            resolved_from_ssh_alias = true;
            resolved
        } else {
            host_str.to_ascii_lowercase()
        }
    } else {
        host_str.to_ascii_lowercase()
    };

    let canonical_host = if effective_host == "ssh.github.com" {
        "github.com".to_string()
    } else {
        effective_host
    };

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

    let sanitized_url = match mode {
        SchemeMode::ScpSsh if scheme_prefix == "git@" => {
            format!("git@{}:{}", host_str, segments.join("/"))
        }
        SchemeMode::Https => {
            if let Some(p) = port {
                format!("https://{}:{p}/{}", host_str, segments.join("/"))
            } else {
                format!("https://{}/{}", host_str, segments.join("/"))
            }
        }
        _ => format!("{scheme_prefix}{}/{}", host_str, segments.join("/")),
    };

    Some(ParsedRemoteUrl {
        host: canonical_host,
        port,
        resolved_from_ssh_alias,
        segments,
        sanitized_url,
    })
}

/// Converts a [`ParsedRemoteUrl`] into a [`ForgeRepoRef`] when its host matches `registry`.
pub fn classify_parsed_remote(
    parsed: &ParsedRemoteUrl,
    registry: &ForgeHostRegistry,
) -> Option<ForgeRepoRef> {
    let kind = registry.classify(&parsed.host)?;
    if kind != ForgeKind::GitLab && parsed.segments.len() != 2 {
        return None;
    }
    let (name, owner_segments) = parsed.segments.split_last()?;
    Some(ForgeRepoRef {
        kind,
        host: parsed.host.clone(),
        port: parsed.port,
        owner: owner_segments.join("/"),
        name: name.clone(),
        full_path: parsed.segments.join("/"),
    })
}

/// Parses and classifies a Git remote URL (SSH scp-style, `ssh://`, `git://`, `https://`, `http://`)
/// into a [`ForgeRepoRef`]. Strips embedded credentials and `.git` suffix safely.
pub fn classify_remote_url(url: &str, self_hosted_gitlab_hosts: &[String]) -> Option<ForgeRepoRef> {
    let registry = ForgeHostRegistry::from_gitlab_hosts(self_hosted_gitlab_hosts);
    let parsed = parse_remote_url(url, false)?;
    classify_parsed_remote(&parsed, &registry)
}

/// Parses and classifies a Git remote URL using a full [`ForgeHostRegistry`] and
/// bounded `ssh -G` alias resolution.
pub fn classify_remote_url_with_registry(
    url: &str,
    registry: &ForgeHostRegistry,
) -> Option<ForgeRepoRef> {
    let parsed = parse_remote_url(url, true)?;
    classify_parsed_remote(&parsed, registry)
}

/// Enumerates all eligible fetch remotes from `git remote -v` output with
/// resolved host, port, forge kind, recognition status, and active marker.
pub fn list_forge_remotes_from_output(
    remote_v_output: &str,
    preferred_remote: Option<&str>,
    registry: &ForgeHostRegistry,
) -> Vec<DiscoveredRemote> {
    list_forge_remotes_from_output_with_resolver(
        remote_v_output,
        preferred_remote,
        registry,
        resolve_ssh_host_alias,
    )
}

pub(crate) fn list_forge_remotes_from_output_with_resolver<F>(
    remote_v_output: &str,
    preferred_remote: Option<&str>,
    registry: &ForgeHostRegistry,
    ssh_resolver: F,
) -> Vec<DiscoveredRemote>
where
    F: Fn(&str) -> Option<String>,
{
    let mut seen_names = std::collections::HashSet::new();
    let mut remotes = Vec::new();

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
        if !seen_names.insert(name.to_string()) {
            continue;
        }
        let Some(parsed) = parse_remote_url_with_resolver(url, true, &ssh_resolver) else {
            continue;
        };
        let repo = classify_parsed_remote(&parsed, registry);
        let kind = repo.as_ref().map(|r| r.kind);
        let recognized = repo.is_some();
        let Some((repo_name, owner_segments)) = parsed.segments.split_last() else {
            continue;
        };
        remotes.push(DiscoveredRemote {
            name: name.to_string(),
            fetch_url: parsed.sanitized_url,
            host: parsed.host,
            port: parsed.port,
            kind,
            recognized,
            is_active: false,
            resolved_from_ssh_alias: parsed.resolved_from_ssh_alias,
            repo,
            owner: owner_segments.join("/"),
            repo_name: repo_name.clone(),
            full_path: parsed.segments.join("/"),
        });
    }

    // Determine active remote: persisted preference (if still present in `.git/config`)
    // -> `origin` (preferring recognized) -> first recognized -> first remote.
    let active_idx = preferred_remote
        .and_then(|pref| remotes.iter().position(|r| r.name == pref))
        .or_else(|| {
            remotes
                .iter()
                .position(|r| r.name == "origin" && r.recognized)
        })
        .or_else(|| remotes.iter().position(|r| r.recognized))
        .or_else(|| remotes.iter().position(|r| r.name == "origin"))
        .or_else(|| if remotes.is_empty() { None } else { Some(0) });

    if let Some(idx) = active_idx {
        remotes[idx].is_active = true;
    }

    remotes
}

/// Lists all eligible fetch remotes for a local Git repository with resolved host,
/// custom HTTPS port, forge kind, recognition status, and active remote flag.
pub fn list_forge_remotes(repo_path: &str) -> Result<Vec<DiscoveredRemote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let preferred = crate::tool_config::active_remote_for_repo(repo_path);
    let registry = configured_forge_hosts();
    Ok(list_forge_remotes_from_output(
        &stdout,
        preferred.as_deref(),
        &registry,
    ))
}

/// Selects the primary trusted forge remote from `git remote -v` output,
/// honoring `preferred_remote` when present and recognized before falling back
/// to `origin` or the first recognized fetch remote.
pub fn pick_forge_remote_with_preference(
    remote_v_output: &str,
    preferred_remote: Option<&str>,
    registry: &ForgeHostRegistry,
) -> Option<NamedForgeRemote> {
    let remotes = list_forge_remotes_from_output(remote_v_output, preferred_remote, registry);
    if let Some(pref) = preferred_remote {
        if let Some(found) = remotes
            .iter()
            .find(|r| r.name == pref && r.recognized)
            .and_then(|r| {
                r.repo.clone().map(|repo| NamedForgeRemote {
                    remote_name: r.name.clone(),
                    repo,
                })
            })
        {
            return Some(found);
        }
    }
    remotes
        .iter()
        .find(|r| r.name == "origin" && r.recognized)
        .or_else(|| remotes.iter().find(|r| r.recognized))
        .and_then(|r| {
            r.repo.clone().map(|repo| NamedForgeRemote {
                remote_name: r.name.clone(),
                repo,
            })
        })
}

/// Selects the primary trusted forge remote from `git remote -v` output.
pub fn pick_forge_remote(
    remote_v_output: &str,
    self_hosted_gitlab_hosts: &[String],
) -> Option<NamedForgeRemote> {
    let registry = ForgeHostRegistry::from_gitlab_hosts(self_hosted_gitlab_hosts);
    pick_forge_remote_with_preference(remote_v_output, None, &registry)
}

/// Reads configured self-hosted GitLab hosts from `WAYLODE_GITLAB_HOSTS` (comma-separated).
#[allow(dead_code)]
pub fn configured_self_hosted_gitlab_hosts() -> Vec<String> {
    parse_env_hosts("WAYLODE_GITLAB_HOSTS")
}

/// Discovers the repository's configured Git forge remote (GitHub, GitLab, or Bitbucket),
/// consulting the persisted active remote before falling back to `origin`.
pub fn discover_forge_remote(repo_path: &str) -> Result<Option<ForgeRepoRef>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stdout = git_text(&repo, &["remote", "-v"])?;
    let preferred = crate::tool_config::active_remote_for_repo(repo_path);
    let registry = configured_forge_hosts();
    Ok(
        pick_forge_remote_with_preference(&stdout, preferred.as_deref(), &registry)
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
    fn parses_ssh_g_hostname_and_resolves_ssh_aliases() {
        let ssh_g_out = "\
user git
hostname ssh.github.com
port 443
";
        assert_eq!(
            parse_ssh_g_hostname(ssh_g_out).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            parse_ssh_g_hostname("hostname ghe.corp.example\n").as_deref(),
            Some("ghe.corp.example")
        );
        assert_eq!(parse_ssh_g_hostname("hostname -bad-flag\n"), None);

        let parsed =
            parse_remote_url_with_resolver("git@github-work:acme/platform.git", true, |alias| {
                (alias == "github-work").then(|| "github.com".to_string())
            })
            .unwrap();
        assert_eq!(parsed.host, "github.com");
        assert_eq!(parsed.port, None);
        assert!(parsed.resolved_from_ssh_alias);
        assert_eq!(parsed.segments, vec!["acme", "platform"]);
        // Original alias is preserved in sanitized fetch URL for git fetch.
        assert_eq!(parsed.sanitized_url, "git@github-work:acme/platform");
    }

    #[test]
    fn preserves_custom_https_ports_on_enterprise_hosts_and_rejects_public_github_ports() {
        let corp = parse_remote_url_with_resolver(
            "https://git.corp.example:8443/eng/app.git",
            false,
            |_| None,
        )
        .unwrap();
        assert_eq!(corp.host, "git.corp.example");
        assert_eq!(corp.port, Some(8443));

        // Port 443 normalizes to None.
        let default_port = parse_remote_url_with_resolver(
            "https://git.corp.example:443/eng/app.git",
            false,
            |_| None,
        )
        .unwrap();
        assert_eq!(default_port.port, None);

        // Public GitHub cloud hosts never accept non-443 ports.
        assert!(parse_remote_url_with_resolver(
            "https://github.com:8443/acme/repo.git",
            false,
            |_| None
        )
        .is_none());
        assert!(parse_remote_url_with_resolver(
            "http://git.corp.example:8080/eng/app.git",
            false,
            |_| { None }
        )
        .is_none());

        let mut registry = ForgeHostRegistry::default();
        registry
            .ui_mappings
            .insert("git.corp.example".to_string(), ForgeKind::GitLab);
        let classified = classify_parsed_remote(&corp, &registry).unwrap();
        assert_eq!(classified.kind, ForgeKind::GitLab);
        assert_eq!(classified.port, Some(8443));
        assert_eq!(classified.authority(), "git.corp.example:8443");
        assert_eq!(
            classified.html_url(),
            "https://git.corp.example:8443/eng/app"
        );
    }

    #[test]
    fn list_forge_remotes_honors_preferred_remote_and_falls_back_cleanly() {
        let output = "\
origin\tgit@github.com:fork/waylode.git (fetch)
origin\tgit@github.com:fork/waylode.git (push)
upstream\tgit@github-work:acme/waylode.git (fetch)
upstream\tgit@github-work:acme/waylode.git (push)
corp\thttps://git.corp.example:8443/eng/waylode.git (fetch)
";
        let registry = ForgeHostRegistry::default();
        let remotes = list_forge_remotes_from_output_with_resolver(
            output,
            Some("upstream"),
            &registry,
            |alias| (alias == "github-work").then(|| "github.com".to_string()),
        );
        assert_eq!(remotes.len(), 3);
        assert_eq!(remotes[0].name, "origin");
        assert!(!remotes[0].is_active);
        assert_eq!(remotes[1].name, "upstream");
        assert!(remotes[1].is_active);
        assert!(remotes[1].resolved_from_ssh_alias);
        assert_eq!(remotes[1].host, "github.com");
        assert!(remotes[1].recognized);

        // Unrecognized enterprise remote is returned with port preserved for UI mapping.
        assert_eq!(remotes[2].name, "corp");
        assert_eq!(remotes[2].host, "git.corp.example");
        assert_eq!(remotes[2].port, Some(8443));
        assert!(!remotes[2].recognized);
        assert_eq!(remotes[2].kind, None);

        // When persisted remote was removed from .git/config, falls back cleanly to origin.
        let fallback = list_forge_remotes_from_output_with_resolver(
            output,
            Some("deleted-remote"),
            &registry,
            |alias| (alias == "github-work").then(|| "github.com".to_string()),
        );
        assert!(fallback[0].is_active);
        assert_eq!(fallback[0].name, "origin");
    }

    #[test]
    fn ui_host_mapping_takes_precedence_over_env_fallback() {
        let mut registry = ForgeHostRegistry::default();
        registry
            .env_mappings
            .insert("git.corp.example".to_string(), ForgeKind::GitLab);
        assert_eq!(
            registry.classify("git.corp.example"),
            Some(ForgeKind::GitLab)
        );
        registry
            .ui_mappings
            .insert("git.corp.example".to_string(), ForgeKind::Bitbucket);
        assert_eq!(
            registry.classify("git.corp.example"),
            Some(ForgeKind::Bitbucket)
        );
    }

    #[test]
    fn persisted_active_remote_and_enterprise_mapping_drive_discovery_and_ssrf_guard() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path);
        crate::tool_config::invalidate_cache();

        // SSRF guard refuses loopback / private / metadata hosts.
        assert!(
            crate::tool_config::set_enterprise_host_mapping("127.0.0.1", ForgeKind::GitLab)
                .is_err()
        );
        assert!(
            crate::tool_config::set_enterprise_host_mapping("localhost", ForgeKind::GitHub)
                .is_err()
        );
        assert!(
            crate::tool_config::set_enterprise_host_mapping("10.0.0.5", ForgeKind::Bitbucket)
                .is_err()
        );
        assert!(crate::tool_config::set_enterprise_host_mapping(
            "169.254.169.254",
            ForgeKind::GitLab
        )
        .is_err());

        // Valid enterprise host mapping persists.
        let saved =
            crate::tool_config::set_enterprise_host_mapping("ghe.corp.example", ForgeKind::GitHub)
                .unwrap();
        assert_eq!(saved.get("ghe.corp.example"), Some(&ForgeKind::GitHub));

        let repo = crate::test_support::git_repo();
        let repo_str = repo.path().to_str().unwrap();
        crate::engine::git_cli::git_text(
            repo.path(),
            &["remote", "add", "origin", "https://github.com/fork/app.git"],
        )
        .unwrap();
        crate::engine::git_cli::git_text(
            repo.path(),
            &[
                "remote",
                "add",
                "upstream",
                "https://ghe.corp.example:8443/corp/app.git",
            ],
        )
        .unwrap();

        // Default prefers origin.
        let initial = crate::github::discover_github_remote(repo_str)
            .unwrap()
            .unwrap();
        assert_eq!(initial.slug(), "fork/app");

        // Persisting active remote `upstream` switches both GitHub and Forge discovery.
        crate::tool_config::set_active_remote_for_repo(repo_str, Some("upstream")).unwrap();
        let switched_gh = crate::github::discover_github_remote(repo_str)
            .unwrap()
            .unwrap();
        assert_eq!(switched_gh.host, "ghe.corp.example");
        assert_eq!(switched_gh.port, Some(8443));
        assert_eq!(switched_gh.slug(), "corp/app");

        let switched_forge = discover_forge_remote(repo_str).unwrap().unwrap();
        assert_eq!(switched_forge.kind, ForgeKind::GitHub);
        assert_eq!(switched_forge.port, Some(8443));
        assert_eq!(switched_forge.full_path, "corp/app");

        // Removing `upstream` from .git/config falls back cleanly to `origin`.
        crate::engine::git_cli::git_text(repo.path(), &["remote", "remove", "upstream"]).unwrap();
        let fallback_gh = crate::github::discover_github_remote(repo_str)
            .unwrap()
            .unwrap();
        assert_eq!(fallback_gh.slug(), "fork/app");
    }
}
