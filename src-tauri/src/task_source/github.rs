//! 100% sign-in-free GitHub Issues `TaskSource` backed by `gh issue list` +
//! `crate::github::{discover_github_remote, probe_gh_cli, gh_unavailable_reason}`.

use super::{
    compute_dedup_key, sanitize_external_task_url, sanitize_snippet, sanitize_title, unix_now_secs,
    NormalizedExternalTask, SourceAvailability, SourceCursor, SourceSyncReport, TaskFilter,
    TaskSource, TaskSourceError, TaskSourceKind,
};
use crate::engine::process::{build_capture_command, run_bounded_capped, MAX_OUTPUT_BYTES};
use crate::github::{
    discover_github_remote, gh_unavailable_reason, probe_gh_cli, GitHubRepoRef, IssueInfo,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use std::time::Duration;

const GH_LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// Persisted non-secret filter preferences for GitHub Issues inbound sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubSourceConfig {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub configured: bool,
    #[serde(default)]
    pub consent_at: Option<i64>,
}

fn default_true() -> bool {
    true
}

impl Default for GitHubSourceConfig {
    fn default() -> Self {
        Self {
            state: Some("open".into()),
            labels: Vec::new(),
            assignee: None,
            enabled: true,
            configured: true,
            consent_at: None,
        }
    }
}

impl GitHubSourceConfig {
    pub fn validate(&self) -> Result<(), TaskSourceError> {
        if let Some(ref state) = self.state {
            let s = state.trim().to_ascii_lowercase();
            if !s.is_empty() && !matches!(s.as_str(), "open" | "closed" | "all") {
                return Err(TaskSourceError::InvalidConfig(
                    "GitHub state filter must be 'open', 'closed', or 'all'.".into(),
                ));
            }
        }
        if self.labels.len() > 20 {
            return Err(TaskSourceError::InvalidConfig(
                "GitHub label filter supports at most 20 labels.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueListFilter {
    pub state: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub limit: Option<usize>,
    pub updated_since: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueTransportError {
    pub code: &'static str,
    pub message: String,
}

impl IssueTransportError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub trait IssueTransport {
    fn resolve_remote(&self, repo_path: &str) -> Result<GitHubRepoRef, IssueTransportError>;

    fn list_issues_filtered(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        filter: &IssueListFilter,
    ) -> Result<(Vec<IssueInfo>, bool), IssueTransportError>;
}

pub struct GhCliIssueTransport;

#[derive(Debug, Deserialize)]
struct GhAuthor {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GhLabel {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GhIssueRaw {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GhAuthor>,
}

impl IssueTransport for GhCliIssueTransport {
    fn resolve_remote(&self, repo_path: &str) -> Result<GitHubRepoRef, IssueTransportError> {
        let remote = discover_github_remote(repo_path)
            .map_err(|e| IssueTransportError::new("github_unavailable", e.into_message()))?;
        remote.ok_or_else(|| {
            IssueTransportError::new(
                "not_github_remote",
                format!("No GitHub remote configured in {repo_path}"),
            )
        })
    }

    fn list_issues_filtered(
        &self,
        _repo_path: &str,
        remote: &GitHubRepoRef,
        filter: &IssueListFilter,
    ) -> Result<(Vec<IssueInfo>, bool), IssueTransportError> {
        let probe = probe_gh_cli();
        if let Some(reason) = gh_unavailable_reason(&probe) {
            return Err(IssueTransportError::new("github_unavailable", reason));
        }
        let slug = format!("{}/{}", remote.owner, remote.name);
        let state = filter.state.as_deref().unwrap_or("open").trim();
        let limit = filter.limit.unwrap_or(30).clamp(1, 100);
        let limit_s = limit.to_string();

        let mut owned_args: Vec<String> = vec![
            "issue".into(),
            "list".into(),
            "--repo".into(),
            slug,
            "--state".into(),
            state.to_string(),
            "--limit".into(),
            limit_s,
            "--json".into(),
            "number,title,state,url,labels,updatedAt,author".into(),
        ];
        for label in &filter.labels {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                owned_args.push("--label".into());
                owned_args.push(trimmed.to_string());
            }
        }
        if let Some(assignee) = filter
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            owned_args.push("--assignee".into());
            owned_args.push(assignee.to_string());
        }
        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let cmd = build_capture_command("gh", &arg_refs, None, &[], None, None);

        let out = run_bounded_capped(cmd, "gh", GH_LIST_TIMEOUT, None, MAX_OUTPUT_BYTES).map_err(
            |e| {
                IssueTransportError::new(
                    "transport",
                    format!("gh issue list: {}", e.into_message()),
                )
            },
        )?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(IssueTransportError::new(
                "transport",
                if stderr.is_empty() {
                    "gh issue list failed".to_string()
                } else {
                    stderr
                },
            ));
        }

        let raw: Vec<GhIssueRaw> = serde_json::from_slice(&out.stdout).map_err(|e| {
            IssueTransportError::new("transport", format!("invalid gh issue JSON: {e}"))
        })?;
        let mut issues: Vec<IssueInfo> = raw
            .into_iter()
            .map(|r| IssueInfo {
                number: r.number,
                title: r.title,
                state: r.state,
                url: r.url,
                labels: r.labels.into_iter().map(|l| l.name).collect(),
                updated_at: r.updated_at,
                author: r.author.map(|a| a.login).unwrap_or_default(),
            })
            .collect();

        if let Some(since) = filter
            .updated_since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            issues.retain(|i| i.updated_at.as_str() > since);
        }
        let truncated = issues.len() >= limit;
        Ok((issues, truncated))
    }
}

pub struct GitHubIssuesSource<'a> {
    transport: &'a dyn IssueTransport,
}

impl<'a> GitHubIssuesSource<'a> {
    pub fn with_transport(transport: &'a dyn IssueTransport) -> Self {
        Self { transport }
    }
}

impl Default for GitHubIssuesSource<'static> {
    fn default() -> Self {
        Self {
            transport: &GhCliIssueTransport,
        }
    }
}

fn map_transport_error(err: IssueTransportError) -> TaskSourceError {
    match err.code {
        "invalid_argument" => TaskSourceError::InvalidFilter(err.message),
        "not_github_remote" => TaskSourceError::NeedsSetup(err.message),
        _ => TaskSourceError::Transport(err.message),
    }
}

impl<'a> TaskSource for GitHubIssuesSource<'a> {
    fn kind(&self) -> TaskSourceKind {
        TaskSourceKind::Github
    }

    fn availability(&self, _config_dir: Option<&Path>) -> SourceAvailability {
        let probe = probe_gh_cli();
        match gh_unavailable_reason(&probe) {
            None => SourceAvailability::Ready,
            Some(reason) => SourceAvailability::NeedsSetup { reason },
        }
    }

    fn fetch_tasks(
        &self,
        repo_path: &str,
        filter: &TaskFilter,
        _config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        let remote = self
            .transport
            .resolve_remote(repo_path)
            .map_err(map_transport_error)?;
        let slug = format!("{}/{}", remote.owner, remote.name);
        let issue_filter = IssueListFilter {
            state: filter.state.clone(),
            labels: filter.labels.clone(),
            assignee: filter.assignee.clone(),
            limit: filter.limit,
            updated_since: filter
                .since_cursor
                .as_ref()
                .map(|c| c.cursor.trim().to_string())
                .filter(|s| !s.is_empty()),
        };

        let (issues, _truncated) = self
            .transport
            .list_issues_filtered(repo_path, &remote, &issue_filter)
            .map_err(map_transport_error)?;

        let mut max_updated_at: Option<String> = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut tasks = Vec::with_capacity(issues.len());
        for issue in issues {
            let external_id = format!("{slug}#{}", issue.number);
            let dedup_key = compute_dedup_key(TaskSourceKind::Github, &slug, &external_id);
            let title_clean = sanitize_title(&issue.title);
            let author_clean = sanitize_title(&issue.author);
            let state_clean = sanitize_title(&issue.state).to_ascii_lowercase();
            let labels_clean: Vec<String> = issue
                .labels
                .iter()
                .map(|l| sanitize_title(l))
                .filter(|l| !l.is_empty())
                .collect();
            let external_url = sanitize_external_task_url(&issue.url);
            let snippet_parts = if labels_clean.is_empty() {
                format!("GitHub issue #{}: {}", issue.number, title_clean)
            } else {
                format!(
                    "GitHub issue #{} [{}]: {}",
                    issue.number,
                    labels_clean.join(", "),
                    title_clean
                )
            };
            let snippet_clean = sanitize_snippet(&snippet_parts);
            let updated_clean = sanitize_title(&issue.updated_at);
            if !updated_clean.is_empty()
                && max_updated_at
                    .as_deref()
                    .is_none_or(|prev| updated_clean.as_str() > prev)
            {
                max_updated_at = Some(updated_clean.clone());
            }

            let provenance = json!({
                "source_kind": "github",
                "repo_slug": slug,
                "issue_number": issue.number,
                "state": state_clean,
                "author": if author_clean.is_empty() { None } else { Some(&author_clean) },
                "updated_at": if updated_clean.is_empty() { None } else { Some(&updated_clean) },
            });

            tasks.push(NormalizedExternalTask {
                external_id,
                source_kind: TaskSourceKind::Github,
                dedup_key,
                title_clean,
                snippet_clean,
                state: state_clean,
                labels: labels_clean,
                assignee: None,
                external_url,
                updated_at: updated_clean,
                provenance,
            });
        }

        let next_cursor = max_updated_at.map(|cursor| SourceCursor {
            source_kind: TaskSourceKind::Github.as_str().to_string(),
            account_id: slug.clone(),
            cursor,
            updated_at: unix_now_secs(),
        });

        Ok(SourceSyncReport {
            source_kind: TaskSourceKind::Github,
            account_id: slug,
            fetched: tasks.len(),
            imported: 0,
            skipped_existing: 0,
            next_cursor,
            tasks,
        })
    }
}

/// Sign-in-free filtered issue listing helper.
pub fn list_repo_issues(
    repo_path: &str,
    state: Option<&str>,
    labels: Option<&[String]>,
    assignee: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<IssueInfo>, CommandError> {
    let filter = IssueListFilter {
        state: state.map(str::to_string),
        labels: labels.unwrap_or(&[]).to_vec(),
        assignee: assignee.map(str::to_string),
        limit,
        updated_since: None,
    };
    let transport = GhCliIssueTransport;
    let remote = transport
        .resolve_remote(repo_path)
        .map_err(|e| CommandError::from(e.message))?;
    let (issues, _truncated) = transport
        .list_issues_filtered(repo_path, &remote, &filter)
        .map_err(|e| CommandError::from(e.message))?;
    Ok(issues)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockIssueTransport {
        slug: String,
        issues: Vec<IssueInfo>,
        recorded_filters: RefCell<Vec<IssueListFilter>>,
    }

    impl IssueTransport for MockIssueTransport {
        fn resolve_remote(&self, _repo_path: &str) -> Result<GitHubRepoRef, IssueTransportError> {
            let (owner, name) = self.slug.split_once('/').unwrap();
            Ok(GitHubRepoRef {
                host: "github.com".into(),
                owner: owner.into(),
                name: name.into(),
            })
        }

        fn list_issues_filtered(
            &self,
            _repo_path: &str,
            _remote: &GitHubRepoRef,
            filter: &IssueListFilter,
        ) -> Result<(Vec<IssueInfo>, bool), IssueTransportError> {
            self.recorded_filters.borrow_mut().push(filter.clone());
            let mut out = self.issues.clone();
            if let Some(since) = filter.updated_since.as_deref() {
                out.retain(|i| i.updated_at.as_str() > since);
            }
            if !filter.labels.is_empty() {
                out.retain(|i| filter.labels.iter().all(|l| i.labels.contains(l)));
            }
            Ok((out, false))
        }
    }

    #[test]
    fn github_issues_source_works_signed_out_and_sanitizes() {
        let fake_gh_token = concat!("ghp_", "Fx7Qa9Lm2Rt8Vw3Yz6Bc1Dn4Ej5Hk0Pq7Su");
        let transport = MockIssueTransport {
            slug: "acme/widgets".into(),
            issues: vec![
                IssueInfo {
                    number: 101,
                    title: format!("Sync \u{202E}settings safely {fake_gh_token}"),
                    state: "OPEN".into(),
                    url: "https://github.com/acme/widgets/issues/101".into(),
                    labels: vec!["sync".into(), "security".into()],
                    updated_at: "2026-11-18T10:00:00Z".into(),
                    author: "alice".into(),
                },
                IssueInfo {
                    number: 102,
                    title: "Other label".into(),
                    state: "OPEN".into(),
                    url: "https://github.com/acme/widgets/issues/102".into(),
                    labels: vec!["docs".into()],
                    updated_at: "2026-11-19T12:00:00Z".into(),
                    author: "bob".into(),
                },
            ],
            recorded_filters: RefCell::new(Vec::new()),
        };

        let source = GitHubIssuesSource::with_transport(&transport);
        assert_eq!(source.kind(), TaskSourceKind::Github);

        let report = source
            .fetch_tasks(
                "/tmp/repo",
                &TaskFilter {
                    labels: vec!["sync".into()],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(report.fetched, 1);
        assert_eq!(report.tasks[0].external_id, "acme/widgets#101");
        assert!(!report.tasks[0].title_clean.contains('\u{202E}'));
        assert!(!report.tasks[0].title_clean.contains(fake_gh_token));
        assert_eq!(
            report.next_cursor.as_ref().unwrap().cursor,
            "2026-11-18T10:00:00Z"
        );
    }
}
