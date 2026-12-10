//! Jira Cloud / Server external issue tracker `TaskSource` adapter.
//!
//! Works 100% locally / BYOK in Waylode Primary without sign-in or relay calls.

use super::{
    compute_dedup_key, load_external_sources_config, sanitize_external_task_url, sanitize_snippet,
    sanitize_title, unix_now_secs, validate_safe_https_url, NormalizedExternalTask,
    SourceAvailability, SourceCursor, SourceSyncReport, TaskFilter, TaskSource, TaskSourceError,
    TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraSourceConfig {
    pub base_url: String,
    pub project_key: String,
    #[serde(default)]
    pub email: Option<String>,
    pub account_id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub consent_at: Option<i64>,
}

impl JiraSourceConfig {
    pub fn validate(&self) -> Result<String, TaskSourceError> {
        let base = validate_safe_https_url(&self.base_url)?;
        if self.project_key.trim().is_empty() || self.project_key.len() > 32 {
            return Err(TaskSourceError::InvalidConfig(
                "Jira project_key must be 1..=32 characters.".into(),
            ));
        }
        if !self
            .project_key
            .trim()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(TaskSourceError::InvalidConfig(
                "Jira project_key may only contain ASCII letters, digits, or underscores.".into(),
            ));
        }
        if self.account_id.trim().is_empty() {
            return Err(TaskSourceError::InvalidConfig(
                "Jira account_id is required.".into(),
            ));
        }
        Ok(base)
    }

    pub fn is_ready_to_connect(&self) -> bool {
        self.enabled && self.configured && self.consent_at.is_some() && self.validate().is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawJiraIssue {
    pub key: String,
    pub summary: String,
    #[serde(default)]
    pub description_excerpt: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub browse_url: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

pub trait JiraTransport {
    fn search_issues(
        &self,
        config: &JiraSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawJiraIssue>, TaskSourceError>;
}

pub struct LiveJiraTransport;

/// Converts an ISO-8601 cursor timestamp (e.g. `2026-11-19T08:00:00Z`) into
/// Jira JQL's `YYYY-MM-DD HH:MM` format, returning `None` if malformed.
pub(crate) fn format_jira_jql_timestamp(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 16 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    // Expect YYYY-MM-DD[T| ]HH:MM
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b' ')
        || bytes[13] != b':'
    {
        return None;
    }
    let date_part = &trimmed[0..10];
    let time_part = &trimmed[11..16];
    if !date_part
        .bytes()
        .enumerate()
        .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return None;
    }
    if !time_part
        .bytes()
        .enumerate()
        .all(|(i, b)| i == 2 || b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{date_part} {time_part}"))
}

/// Builds a safe Jira JQL query from validated config and optional status / `since_cursor` filters.
pub(crate) fn build_jira_jql(config: &JiraSourceConfig, filter: &TaskFilter) -> String {
    let mut clauses = vec![format!("project = {}", config.project_key.trim())];
    if let Some(state) = filter
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let safe_state: String = state
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '_')
            .collect();
        if !safe_state.is_empty() {
            clauses.push(format!("status = \"{safe_state}\""));
        }
    }
    if let Some(since_jql) = filter
        .since_cursor
        .as_ref()
        .and_then(|c| format_jira_jql_timestamp(&c.cursor))
    {
        clauses.push(format!("updated >= \"{since_jql}\""));
    }
    format!("{} ORDER BY updated DESC", clauses.join(" AND "))
}

impl JiraTransport for LiveJiraTransport {
    fn search_issues(
        &self,
        config: &JiraSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawJiraIssue>, TaskSourceError> {
        let base = config.validate()?;
        let jql = build_jira_jql(config, filter);
        let limit = filter.limit.unwrap_or(25).clamp(1, 50);
        let tasks = crate::github::forge::trackers::fetch_jira_issues(
            base.trim_end_matches('/'),
            &jql,
            config.email.as_deref(),
            limit,
        )
        .map_err(|e| TaskSourceError::Transport(e.into_message()))?;
        Ok(tasks
            .into_iter()
            .map(|t| RawJiraIssue {
                key: t.external_key,
                summary: t.title,
                description_excerpt: t.description,
                status: t.status,
                labels: t.labels,
                assignee: None,
                browse_url: Some(t.external_url),
                updated_at: t.updated_at,
            })
            .collect())
    }
}

pub struct JiraAdapter<'a> {
    config: Option<JiraSourceConfig>,
    transport: Option<&'a dyn JiraTransport>,
}

impl<'a> JiraAdapter<'a> {
    pub fn new(config: Option<JiraSourceConfig>, transport: Option<&'a dyn JiraTransport>) -> Self {
        Self { config, transport }
    }

    fn resolve_config(
        &self,
        config_dir: Option<&Path>,
    ) -> Result<JiraSourceConfig, TaskSourceError> {
        if let Some(cfg) = &self.config {
            return Ok(cfg.clone());
        }
        let file = load_external_sources_config(config_dir)?;
        file.and_then(|c| c.jira).ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Jira is not configured yet. Add base_url, project_key, and consent in Settings."
                    .into(),
            )
        })
    }
}

impl Default for JiraAdapter<'static> {
    fn default() -> Self {
        Self {
            config: None,
            transport: Some(&LiveJiraTransport),
        }
    }
}

fn normalize_jira_issue(
    cfg: &JiraSourceConfig,
    issue: &RawJiraIssue,
) -> Result<NormalizedExternalTask, TaskSourceError> {
    let key = sanitize_title(&issue.key);
    if key.is_empty() {
        return Err(TaskSourceError::InvalidFilter(
            "Jira issue is missing key.".into(),
        ));
    }
    let scope = format!("{}:{}", cfg.account_id.trim(), cfg.project_key.trim());
    let dedup_key = compute_dedup_key(TaskSourceKind::Jira, &scope, &key);
    let title_clean = sanitize_title(&issue.summary);
    let snippet_clean = sanitize_snippet(if issue.description_excerpt.trim().is_empty() {
        &title_clean
    } else {
        &issue.description_excerpt
    });
    let state = sanitize_title(&issue.status).to_ascii_lowercase();
    let labels: Vec<String> = issue
        .labels
        .iter()
        .map(|l| sanitize_title(l))
        .filter(|l| !l.is_empty())
        .collect();
    let assignee = issue
        .assignee
        .as_deref()
        .map(sanitize_title)
        .filter(|s| !s.is_empty());
    let updated_at = sanitize_title(&issue.updated_at);
    let base = cfg.validate()?;
    let fallback_url = format!("{}/browse/{key}", base.trim_end_matches('/'));
    let external_url = issue
        .browse_url
        .as_deref()
        .and_then(sanitize_external_task_url)
        .or_else(|| sanitize_external_task_url(&fallback_url));

    let provenance = json!({
        "source_kind": "jira",
        "project_key": cfg.project_key.trim(),
        "issue_key": key,
        "status": state,
        "updated_at": updated_at,
    });

    Ok(NormalizedExternalTask {
        external_id: key,
        source_kind: TaskSourceKind::Jira,
        dedup_key,
        title_clean,
        snippet_clean,
        state,
        labels,
        assignee,
        external_url,
        updated_at,
        provenance,
    })
}

impl<'a> TaskSource for JiraAdapter<'a> {
    fn kind(&self) -> TaskSourceKind {
        TaskSourceKind::Jira
    }

    fn availability(&self, config_dir: Option<&Path>) -> SourceAvailability {
        match self.resolve_config(config_dir) {
            Ok(cfg) if !cfg.enabled => SourceAvailability::Disabled {
                reason: "Jira source is disabled in Settings.".into(),
            },
            Ok(cfg) if !cfg.configured || cfg.consent_at.is_none() => {
                SourceAvailability::NeedsSetup {
                    reason: "Jira setup and user consent required before fetching issues.".into(),
                }
            }
            Ok(cfg) => match cfg.validate() {
                Ok(_) => SourceAvailability::Ready,
                Err(err) => SourceAvailability::NeedsSetup {
                    reason: err.to_string(),
                },
            },
            Err(TaskSourceError::NeedsSetup(reason)) => SourceAvailability::NeedsSetup { reason },
            Err(err) => SourceAvailability::NeedsSetup {
                reason: err.to_string(),
            },
        }
    }

    fn fetch_tasks(
        &self,
        _repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        let cfg = self.resolve_config(config_dir)?;
        if !cfg.enabled {
            return Err(TaskSourceError::Disabled(
                "Jira adapter is disabled.".into(),
            ));
        }
        if !cfg.configured || cfg.consent_at.is_none() {
            return Err(TaskSourceError::NeedsSetup(
                "Jira adapter requires configuration and explicit consent.".into(),
            ));
        }
        cfg.validate()?;

        let transport = self.transport.ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Jira credentials/transport not configured yet (BYOK token required).".into(),
            )
        })?;
        let raw_issues = transport.search_issues(&cfg, filter)?;
        let since = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut max_updated = since.clone();

        let mut tasks = Vec::with_capacity(raw_issues.len());
        for raw in &raw_issues {
            let task = normalize_jira_issue(&cfg, raw)?;
            if let Some(ref since_ts) = since {
                if !task.updated_at.is_empty() && task.updated_at.as_str() <= since_ts.as_str() {
                    continue;
                }
            }
            if !task.updated_at.is_empty()
                && max_updated
                    .as_deref()
                    .is_none_or(|prev| task.updated_at.as_str() > prev)
            {
                max_updated = Some(task.updated_at.clone());
            }
            tasks.push(task);
        }

        let next_cursor = max_updated.map(|cursor| SourceCursor {
            source_kind: TaskSourceKind::Jira.as_str().to_string(),
            account_id: cfg.account_id.clone(),
            cursor,
            updated_at: unix_now_secs(),
        });

        Ok(SourceSyncReport {
            source_kind: TaskSourceKind::Jira,
            account_id: cfg.account_id,
            fetched: tasks.len(),
            imported: 0,
            skipped_existing: 0,
            next_cursor,
            tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockJiraTransport {
        issues: Vec<RawJiraIssue>,
    }

    impl JiraTransport for MockJiraTransport {
        fn search_issues(
            &self,
            _config: &JiraSourceConfig,
            _filter: &TaskFilter,
        ) -> Result<Vec<RawJiraIssue>, TaskSourceError> {
            Ok(self.issues.clone())
        }
    }

    fn valid_jira_config() -> JiraSourceConfig {
        JiraSourceConfig {
            base_url: "https://acme.atlassian.net".into(),
            project_key: "GP".into(),
            email: Some("dev@example.com".into()),
            account_id: "jira-acct-1".into(),
            enabled: true,
            configured: true,
            consent_at: Some(1_700_000_000),
        }
    }

    #[test]
    fn jira_adapter_works_without_sign_in_and_needs_setup_fail_closed() {
        let adapter = JiraAdapter::default();
        assert!(matches!(
            adapter.availability(None),
            SourceAvailability::NeedsSetup { .. }
        ));
        assert!(matches!(
            adapter.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
            Err(TaskSourceError::NeedsSetup(_))
        ));

        let transport = MockJiraTransport { issues: vec![] };
        let configured = JiraAdapter::new(Some(valid_jira_config()), Some(&transport));
        assert_eq!(configured.availability(None), SourceAvailability::Ready);
        let report = configured
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .expect("jira adapter works signed out once configured");
        assert_eq!(report.fetched, 0);
    }

    #[test]
    fn jira_adapter_validates_https_and_normalizes_with_mock_transport() {
        let mut bad_cfg = valid_jira_config();
        bad_cfg.base_url = "http://127.0.0.1:8080".into();
        let bad_adapter = JiraAdapter::new(Some(bad_cfg), None);
        assert!(matches!(
            bad_adapter.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
            Err(TaskSourceError::InvalidConfig(_))
        ));

        let fake_sk = concat!("sk-", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0U1v2W3x4");
        let transport = MockJiraTransport {
            issues: vec![RawJiraIssue {
                key: "GP-12".into(),
                summary: format!("Audit \u{202E}Jira token {fake_sk}"),
                description_excerpt: "Verify cursor".into(),
                status: "In Progress".into(),
                labels: vec!["cloud".into()],
                assignee: Some("alice".into()),
                browse_url: None,
                updated_at: "2026-11-19T08:00:00Z".into(),
            }],
        };
        let adapter = JiraAdapter::new(Some(valid_jira_config()), Some(&transport));
        let report = adapter
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .unwrap();
        assert_eq!(report.fetched, 1);
        assert_eq!(report.tasks[0].source_kind, TaskSourceKind::Jira);
        assert_eq!(report.tasks[0].external_id, "GP-12");
        assert!(!report.tasks[0].title_clean.contains('\u{202E}'));
        assert!(!report.tasks[0].title_clean.contains(fake_sk));
        assert_eq!(
            report.tasks[0].external_url.as_deref(),
            Some("https://acme.atlassian.net/browse/GP-12")
        );
        assert_eq!(
            report.next_cursor.as_ref().unwrap().cursor,
            "2026-11-19T08:00:00Z"
        );

        // Incremental sync with since_cursor skips unchanged issues.
        let incremental = adapter
            .fetch_tasks(
                "/tmp/repo",
                &TaskFilter {
                    since_cursor: report.next_cursor.clone(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(incremental.fetched, 0);
    }

    #[test]
    fn build_jira_jql_applies_status_and_since_cursor() {
        let cfg = valid_jira_config();
        let filter = TaskFilter {
            state: Some("In Progress".into()),
            since_cursor: Some(SourceCursor {
                source_kind: "jira".into(),
                account_id: "jira-acct-1".into(),
                cursor: "2026-11-19T08:45:12Z".into(),
                updated_at: 1_700_000_000,
            }),
            ..Default::default()
        };
        let jql = build_jira_jql(&cfg, &filter);
        assert_eq!(
            jql,
            r#"project = GP AND status = "In Progress" AND updated >= "2026-11-19 08:45" ORDER BY updated DESC"#
        );
        assert!(format_jira_jql_timestamp("not-a-date").is_none());
    }
}
