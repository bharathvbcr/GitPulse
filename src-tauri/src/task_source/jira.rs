//! Jira Cloud / Server external issue tracker `TaskSource` adapter.
//!
//! Works 100% locally / BYOK in Waylode Primary without sign-in or relay calls.

use super::{
    compute_dedup_key, external_source_availability, fetch_external_tasks,
    sanitize_external_task_url, sanitize_snippet, sanitize_title, validate_safe_https_url,
    ExternalSourceConfig, ExternalSourceMessages, NormalizedExternalTask, SourceAvailability,
    SourceSyncReport, TaskFilter, TaskSource, TaskSourceError, TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

const JIRA_MESSAGES: ExternalSourceMessages = ExternalSourceMessages {
    missing_config:
        "Jira is not configured yet. Add base_url, project_key, and consent in Settings.",
    availability_disabled: "Jira source is disabled in Settings.",
    availability_needs_consent: "Jira setup and user consent required before fetching issues.",
    fetch_disabled: "Jira adapter is disabled.",
    fetch_needs_consent: "Jira adapter requires configuration and explicit consent.",
    missing_transport: "Jira credentials/transport not configured yet (BYOK token required).",
};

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
        self.is_ready_to_connect_default()
    }
}

impl ExternalSourceConfig for JiraSourceConfig {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn configured(&self) -> bool {
        self.configured
    }

    fn consent_at(&self) -> Option<i64> {
        self.consent_at
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    fn validate_config(&self) -> Result<(), TaskSourceError> {
        self.validate().map(|_| ())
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

impl JiraTransport for LiveJiraTransport {
    fn search_issues(
        &self,
        config: &JiraSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawJiraIssue>, TaskSourceError> {
        let base = config.validate()?;
        let mut jql = format!(
            "project = {} ORDER BY updated DESC",
            config.project_key.trim()
        );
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
                jql = format!(
                    "project = {} AND status = \"{}\" ORDER BY updated DESC",
                    config.project_key.trim(),
                    safe_state
                );
            }
        }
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
        external_source_availability(self.config.as_ref(), config_dir, |c| c.jira, &JIRA_MESSAGES)
    }

    fn fetch_tasks(
        &self,
        _repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        fetch_external_tasks(
            TaskSourceKind::Jira,
            self.config.as_ref(),
            self.transport,
            filter,
            config_dir,
            &JIRA_MESSAGES,
            |c| c.jira,
            |transport, cfg, filter| transport.search_issues(cfg, filter),
            normalize_jira_issue,
        )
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
    }
}
