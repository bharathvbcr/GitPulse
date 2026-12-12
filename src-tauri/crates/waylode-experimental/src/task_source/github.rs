//! 100% sign-in-free GitHub Issues `TaskSource` prototype.
//!
//! Uses a pluggable [`IssueTransport`] trait so callers can inject a host `gh`
//! CLI runner or mock transport without linking `waylode_lib`.

use super::{
    compute_dedup_key, sanitize_external_task_url, sanitize_snippet, sanitize_title, unix_now_secs,
    NormalizedExternalTask, SourceAvailability, SourceCursor, SourceSyncReport, TaskFilter,
    TaskSource, TaskSourceError, TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepoRef {
    pub host: String,
    pub owner: String,
    pub name: String,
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

impl IssueTransport for GhCliIssueTransport {
    fn resolve_remote(&self, _repo_path: &str) -> Result<GitHubRepoRef, IssueTransportError> {
        Err(IssueTransportError::new(
            "github_unavailable",
            "Live gh CLI transport requires a host IssueTransport implementation in waylode-experimental.",
        ))
    }

    fn list_issues_filtered(
        &self,
        _repo_path: &str,
        _remote: &GitHubRepoRef,
        _filter: &IssueListFilter,
    ) -> Result<(Vec<IssueInfo>, bool), IssueTransportError> {
        Err(IssueTransportError::new(
            "github_unavailable",
            "Live gh CLI transport requires a host IssueTransport implementation in waylode-experimental.",
        ))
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
        SourceAvailability::NeedsSetup {
            reason:
                "GitHub Issues task_source is experimental and requires an explicit IssueTransport."
                    .into(),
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
) -> Result<Vec<IssueInfo>, TaskSourceError> {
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
        .map_err(map_transport_error)?;
    let (issues, _truncated) = transport
        .list_issues_filtered(repo_path, &remote, &filter)
        .map_err(map_transport_error)?;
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
