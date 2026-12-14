//! 100% sign-in-free GitHub Issues `TaskSource` backed by `gh api` against
//! `/repos/{owner}/{repo}/issues` +
//! `crate::github::{api_host_flags, discover_github_remote, probe_gh_cli, gh_unavailable_reason}`.

use super::{
    compute_dedup_key, sanitize_external_task_url, sanitize_snippet, sanitize_title, unix_now_secs,
    NormalizedExternalTask, SourceAvailability, SourceCursor, SourceSyncReport, TaskFilter,
    TaskSource, TaskSourceError, TaskSourceKind,
};
use crate::engine::process::{build_capture_command, run_bounded_capped, MAX_OUTPUT_BYTES};
use crate::github::{
    api_host_flags, discover_github_remote, gh_unavailable_reason, probe_gh_cli, GitHubRepoRef,
    IssueInfo,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use std::time::Duration;

const GH_LIST_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_ISSUE_LIMIT: usize = 30;
const MAX_ISSUE_LIMIT: usize = 1_000;
const MAX_PER_PAGE: usize = 100;
/// Bounds REST pagination per sync call so a large repository cannot exhaust
/// GitHub rate limits in a single sync pass.
const MAX_ISSUE_PAGES: usize = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueListFilter {
    pub state: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub limit: Option<usize>,
    pub updated_since: Option<String>,
}

/// Structured result returned by [`list_repo_issues`] so callers can distinguish
/// a complete issue listing from one cut short by the requested limit or page cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoIssuesPage {
    pub issues: Vec<IssueInfo>,
    pub truncated: bool,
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
struct GhRestIssueRaw {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    user: Option<GhAuthor>,
    /// GitHub's `/repos/{owner}/{repo}/issues` endpoint includes pull requests
    /// with a non-null `pull_request` object; exclude them so only issues sync.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn build_issues_api_endpoint(
    remote: &GitHubRepoRef,
    filter: &IssueListFilter,
    per_page: usize,
) -> String {
    let state = filter
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("open");
    let mut params = vec![
        format!("state={}", percent_encode_query_value(state)),
        "sort=updated".to_string(),
        "direction=desc".to_string(),
        format!("per_page={}", per_page.clamp(1, MAX_PER_PAGE)),
    ];
    if let Some(since) = filter
        .updated_since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.push(format!("since={}", percent_encode_query_value(since)));
    }
    let labels: Vec<String> = filter
        .labels
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(percent_encode_query_value)
        .collect();
    if !labels.is_empty() {
        params.push(format!("labels={}", labels.join(",")));
    }
    if let Some(assignee) = filter
        .assignee
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.push(format!("assignee={}", percent_encode_query_value(assignee)));
    }
    format!(
        "/repos/{}/{}/issues?{}",
        remote.owner,
        remote.name,
        params.join("&")
    )
}

fn build_gh_api_args(remote: &GitHubRepoRef, endpoint: &str) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "--include".to_string(),
        endpoint.to_string(),
    ];
    args.extend(api_host_flags(remote));
    args
}

fn split_http_headers_and_body(raw: &[u8]) -> (&str, &[u8]) {
    let mut cursor = raw;
    let mut last_headers = "";
    loop {
        if !cursor.starts_with(b"HTTP/") {
            return (last_headers, cursor);
        }
        let split_crlf = cursor
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4usize));
        let split_lf = cursor
            .windows(2)
            .position(|w| w == b"\n\n")
            .map(|p| (p, 2usize));
        let split = match (split_crlf, split_lf) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some((pos, sep_len)) = split else {
            return (last_headers, cursor);
        };
        last_headers = std::str::from_utf8(&cursor[..pos]).unwrap_or("");
        cursor = &cursor[pos + sep_len..];
    }
}

fn normalize_next_link_for_remote(url: &str, remote: &GitHubRepoRef) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.starts_with('/') {
        return Some(trimmed.to_string());
    }
    let rest = trimmed.strip_prefix("https://")?;
    let (authority, path_and_query) = rest.split_once('/')?;
    let host = authority.split(':').next().unwrap_or(authority);
    let ghe_api_host = format!("api.{}", remote.host);
    let expected_host = if remote.host.eq_ignore_ascii_case("github.com") {
        "api.github.com"
    } else if remote.host.to_ascii_lowercase().ends_with(".ghe.com") {
        ghe_api_host.as_str()
    } else {
        remote.host.as_str()
    };
    if !host.eq_ignore_ascii_case(expected_host) {
        return None;
    }
    let full_path = format!("/{path_and_query}");
    if !remote.host.eq_ignore_ascii_case("github.com") {
        if let Some(stripped) = full_path.strip_prefix("/api/v3") {
            if stripped.starts_with('/') {
                return Some(stripped.to_string());
            }
        }
    }
    Some(full_path)
}

fn parse_next_link(headers: &str, remote: &GitHubRepoRef) -> Option<String> {
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("link") {
            continue;
        }
        for part in value.split(',') {
            let mut segments = part.split(';');
            let Some(url_part) = segments.next().map(str::trim) else {
                continue;
            };
            let is_next = segments.any(|param| {
                let param = param.trim();
                param.eq_ignore_ascii_case("rel=\"next\"") || param.eq_ignore_ascii_case("rel=next")
            });
            if !is_next {
                continue;
            }
            if let Some(inner) = url_part.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                if let Some(normalized) = normalize_next_link_for_remote(inner, remote) {
                    return Some(normalized);
                }
            }
        }
    }
    None
}

fn list_issues_with_runner<F>(
    remote: &GitHubRepoRef,
    filter: &IssueListFilter,
    mut run_gh_api: F,
) -> Result<(Vec<IssueInfo>, bool), IssueTransportError>
where
    F: FnMut(&[String]) -> Result<Vec<u8>, IssueTransportError>,
{
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_ISSUE_LIMIT)
        .clamp(1, MAX_ISSUE_LIMIT);
    let per_page = limit.min(MAX_PER_PAGE);
    let since = filter
        .updated_since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut endpoint = build_issues_api_endpoint(remote, filter, per_page);
    let mut issues: Vec<IssueInfo> = Vec::new();

    for page_idx in 0..MAX_ISSUE_PAGES {
        let args = build_gh_api_args(remote, &endpoint);
        let stdout = run_gh_api(&args)?;
        let (headers, body) = split_http_headers_and_body(&stdout);
        let next_link = parse_next_link(headers, remote);

        let raw: Vec<GhRestIssueRaw> = serde_json::from_slice(body).map_err(|e| {
            IssueTransportError::new("transport", format!("invalid gh api issues JSON: {e}"))
        })?;

        for r in raw {
            if r.pull_request.is_some() {
                continue;
            }
            if let Some(since_ts) = since {
                if r.updated_at.as_str() <= since_ts {
                    continue;
                }
            }
            if issues.len() >= limit {
                return Ok((issues, true));
            }
            issues.push(IssueInfo {
                number: r.number,
                title: r.title,
                state: r.state,
                url: r.html_url,
                labels: r.labels.into_iter().map(|l| l.name).collect(),
                updated_at: r.updated_at,
                author: r.user.map(|u| u.login).unwrap_or_default(),
            });
        }

        let Some(next) = next_link else {
            return Ok((issues, false));
        };
        if issues.len() >= limit || page_idx + 1 >= MAX_ISSUE_PAGES {
            return Ok((issues, true));
        }
        endpoint = next;
    }

    Ok((issues, true))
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
        list_issues_with_runner(remote, filter, |owned_args| {
            let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
            let cmd = build_capture_command("gh", &arg_refs, None, &[], None, None);
            let out = run_bounded_capped(cmd, "gh", GH_LIST_TIMEOUT, None, MAX_OUTPUT_BYTES)
                .map_err(|e| {
                    IssueTransportError::new(
                        "transport",
                        format!("gh api issues: {}", e.into_message()),
                    )
                })?;
            if !out.success {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(IssueTransportError::new(
                    "transport",
                    if stderr.is_empty() {
                        "gh api issues failed".to_string()
                    } else {
                        stderr
                    },
                ));
            }
            Ok(out.stdout)
        })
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

        let (issues, truncated) = self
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

        // When results are truncated under `direction=desc`, older matching
        // issues were omitted. Do not advance `next_cursor` past the incoming
        // cursor or the next sync would skip those older issues permanently.
        let next_cursor_value = if truncated {
            filter
                .since_cursor
                .as_ref()
                .map(|c| c.cursor.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            max_updated_at
        };

        let next_cursor = next_cursor_value.map(|cursor| SourceCursor {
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
            truncated,
            next_cursor,
            tasks,
        })
    }
}

/// Sign-in-free filtered issue listing helper returning both the issues and
/// whether additional pages or records remained beyond the requested limit.
pub fn list_repo_issues(
    repo_path: &str,
    state: Option<&str>,
    labels: Option<&[String]>,
    assignee: Option<&str>,
    limit: Option<usize>,
) -> Result<RepoIssuesPage, CommandError> {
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
    let (issues, truncated) = transport
        .list_issues_filtered(repo_path, &remote, &filter)
        .map_err(|e| CommandError::from(e.message))?;
    Ok(RepoIssuesPage { issues, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockIssueTransport {
        slug: String,
        issues: Vec<IssueInfo>,
        truncated: bool,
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
            Ok((out, self.truncated))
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
            truncated: false,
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
        assert!(!report.truncated);
        assert_eq!(report.tasks[0].external_id, "acme/widgets#101");
        assert!(!report.tasks[0].title_clean.contains('\u{202E}'));
        assert!(!report.tasks[0].title_clean.contains(fake_gh_token));
        assert_eq!(
            report.next_cursor.as_ref().unwrap().cursor,
            "2026-11-18T10:00:00Z"
        );
    }

    #[test]
    fn github_issues_source_preserves_truncated_and_holds_cursor() {
        let transport = MockIssueTransport {
            slug: "acme/widgets".into(),
            issues: vec![IssueInfo {
                number: 101,
                title: "Newest issue".into(),
                state: "OPEN".into(),
                url: "https://github.com/acme/widgets/issues/101".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-11-18T10:00:00Z".into(),
                author: "alice".into(),
            }],
            truncated: true,
            recorded_filters: RefCell::new(Vec::new()),
        };

        let source = GitHubIssuesSource::with_transport(&transport);

        // Without an incoming cursor, a truncated sync must not invent one
        // from the newest returned issue (older issues were omitted).
        let report_no_cursor = source
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .unwrap();
        assert!(report_no_cursor.truncated);
        assert!(report_no_cursor.next_cursor.is_none());

        // With an incoming cursor, a truncated sync preserves it instead of
        // advancing past omitted older issues.
        let report_with_cursor = source
            .fetch_tasks(
                "/tmp/repo",
                &TaskFilter {
                    since_cursor: Some(SourceCursor {
                        source_kind: "github".into(),
                        account_id: "acme/widgets".into(),
                        cursor: "2026-11-17T00:00:00Z".into(),
                        updated_at: 1_700_000_000,
                    }),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert!(report_with_cursor.truncated);
        assert_eq!(
            report_with_cursor.next_cursor.as_ref().unwrap().cursor,
            "2026-11-17T00:00:00Z"
        );
    }

    #[test]
    fn rest_transport_sends_server_side_filters_host_flags_excludes_prs_and_paginates() {
        let ghe_remote = GitHubRepoRef {
            host: "github.corp.example".into(),
            owner: "acme".into(),
            name: "widgets".into(),
        };
        let filter = IssueListFilter {
            state: Some("all".into()),
            labels: vec!["bug".into(), "help wanted".into()],
            assignee: Some("alice".into()),
            limit: Some(3),
            updated_since: Some("2026-11-18T00:00:00Z".into()),
        };

        let mut calls: Vec<Vec<String>> = Vec::new();
        let pages = [
            concat!(
                "HTTP/2 200 \r\n",
                "Link: <https://github.corp.example/api/v3/repositories/42/issues?state=all&page=2>; rel=\"next\", ",
                "<https://github.corp.example/api/v3/repositories/42/issues?state=all&page=3>; rel=\"last\"\r\n",
                "\r\n",
                "[",
                "{\"number\":10,\"title\":\"Real issue 1\",\"state\":\"open\",\"html_url\":\"https://github.corp.example/acme/widgets/issues/10\",\"labels\":[{\"name\":\"bug\"}],\"updated_at\":\"2026-11-19T01:00:00Z\",\"user\":{\"login\":\"alice\"}},",
                "{\"number\":11,\"title\":\"PR disguised as issue\",\"state\":\"open\",\"html_url\":\"https://github.corp.example/acme/widgets/pull/11\",\"labels\":[],\"updated_at\":\"2026-11-19T02:00:00Z\",\"user\":{\"login\":\"bob\"},\"pull_request\":{\"url\":\"https://github.corp.example/api/v3/repos/acme/widgets/pulls/11\"}},",
                "{\"number\":12,\"title\":\"Exact since boundary\",\"state\":\"open\",\"html_url\":\"https://github.corp.example/acme/widgets/issues/12\",\"labels\":[],\"updated_at\":\"2026-11-18T00:00:00Z\",\"user\":{\"login\":\"carol\"}}",
                "]"
            ),
            concat!(
                "HTTP/2 200 \r\n",
                "\r\n",
                "[",
                "{\"number\":13,\"title\":\"Real issue 2\",\"state\":\"closed\",\"html_url\":\"https://github.corp.example/acme/widgets/issues/13\",\"labels\":[],\"updated_at\":\"2026-11-20T01:00:00Z\",\"user\":{\"login\":\"dave\"}},",
                "{\"number\":14,\"title\":\"Real issue 3\",\"state\":\"open\",\"html_url\":\"https://github.corp.example/acme/widgets/issues/14\",\"labels\":[],\"updated_at\":\"2026-11-21T01:00:00Z\",\"user\":{\"login\":\"erin\"}}",
                "]"
            ),
        ];

        let mut page_iter = pages.into_iter();
        let (issues, truncated) = list_issues_with_runner(&ghe_remote, &filter, |args| {
            calls.push(args.to_vec());
            Ok(page_iter.next().expect("extra page").as_bytes().to_vec())
        })
        .expect("list_issues_with_runner");

        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0][0], "api");
        assert_eq!(calls[0][1], "--include");
        assert!(calls[0][2].starts_with("/repos/acme/widgets/issues?"));
        assert!(calls[0][2].contains("state=all"));
        assert!(calls[0][2].contains("sort=updated"));
        assert!(calls[0][2].contains("direction=desc"));
        assert!(calls[0][2].contains("per_page=3"));
        assert!(calls[0][2].contains("since=2026-11-18T00%3A00%3A00Z"));
        assert!(calls[0][2].contains("labels=bug,help%20wanted"));
        assert!(calls[0][2].contains("assignee=alice"));
        assert_eq!(&calls[0][3..], &["--hostname", "github.corp.example"]);

        // Second page follows Link rel="next" with /api/v3 stripped for GHE host pinning.
        assert_eq!(calls[1][2], "/repositories/42/issues?state=all&page=2");
        assert_eq!(&calls[1][3..], &["--hostname", "github.corp.example"]);

        // PR #11 and boundary-timestamp #12 were excluded; exact 3 issues on final page => not truncated.
        assert_eq!(
            issues.iter().map(|i| i.number).collect::<Vec<_>>(),
            vec![10, 13, 14]
        );
        assert!(
            !truncated,
            "final page with no rel=next must not be truncated"
        );
    }

    #[test]
    fn rest_transport_marks_truncated_when_more_issues_or_pages_exist() {
        let remote = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "widgets".into(),
        };
        let filter = IssueListFilter {
            limit: Some(2),
            ..Default::default()
        };

        // Case 1: exact limit on page 1, but rel="next" exists => truncated: true.
        let page_with_next = concat!(
            "HTTP/2 200\r\n",
            "Link: <https://api.github.com/repositories/1/issues?page=2>; rel=\"next\"\r\n",
            "\r\n",
            "[",
            "{\"number\":1,\"title\":\"A\",\"state\":\"open\",\"html_url\":\"https://github.com/acme/widgets/issues/1\",\"labels\":[],\"updated_at\":\"2026-11-19T01:00:00Z\",\"user\":{\"login\":\"a\"}},",
            "{\"number\":2,\"title\":\"B\",\"state\":\"open\",\"html_url\":\"https://github.com/acme/widgets/issues/2\",\"labels\":[],\"updated_at\":\"2026-11-19T02:00:00Z\",\"user\":{\"login\":\"b\"}}",
            "]"
        );
        let (issues, truncated) = list_issues_with_runner(&remote, &filter, |args| {
            // github.com omits --hostname
            assert_eq!(args.len(), 3);
            Ok(page_with_next.as_bytes().to_vec())
        })
        .expect("page_with_next");
        assert_eq!(issues.len(), 2);
        assert!(truncated);

        // Case 2: foreign host in Link header is ignored rather than followed.
        assert_eq!(
            parse_next_link(
                "Link: <https://evil.example/repositories/1/issues?page=2>; rel=\"next\"",
                &remote
            ),
            None
        );

        // Case 3: *.ghe.com remotes accept api.<tenant>.ghe.com Link headers.
        let ghe_cloud_remote = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "acme".into(),
            name: "widgets".into(),
        };
        assert_eq!(
            parse_next_link(
                "Link: <https://api.acme.ghe.com/repositories/7/issues?page=2>; rel=\"next\"",
                &ghe_cloud_remote
            ),
            Some("/repositories/7/issues?page=2".to_string())
        );
    }
}
