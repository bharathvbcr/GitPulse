//! Linear external issue tracker `TaskSource` adapter (100% local / BYOK, zero sign-in).

use super::{
    compute_dedup_key, external_source_availability, fetch_external_tasks,
    sanitize_external_task_url, sanitize_snippet, sanitize_title, ExternalSourceConfig,
    ExternalSourceMessages, NormalizedExternalTask, SourceAvailability, SourceSyncReport,
    TaskFilter, TaskSource, TaskSourceError, TaskSourceKind,
};
use crate::github::forge::trackers::{fetch_linear_issues, TrackerIssue};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

const LINEAR_MESSAGES: ExternalSourceMessages = ExternalSourceMessages {
    missing_config: "Linear is not configured yet. Add account_id and consent in Settings.",
    availability_disabled: "Linear source is disabled in Settings.",
    availability_needs_consent: "Linear setup and user consent required before fetching issues.",
    fetch_disabled: "Linear adapter is disabled.",
    fetch_needs_consent: "Linear adapter requires configuration and explicit consent.",
    missing_transport: "Linear credentials/transport not configured yet (BYOK token required).",
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearSourceConfig {
    #[serde(default)]
    pub team_key: Option<String>,
    pub account_id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub consent_at: Option<i64>,
}

impl LinearSourceConfig {
    pub fn validate(&self) -> Result<(), TaskSourceError> {
        if let Some(ref key) = self.team_key {
            let trimmed = key.trim();
            if trimmed.len() > 32
                || !trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                return Err(TaskSourceError::InvalidConfig(
                    "Linear team_key may only contain ASCII letters, digits, '_' or '-'.".into(),
                ));
            }
        }
        if self.account_id.trim().is_empty() {
            return Err(TaskSourceError::InvalidConfig(
                "Linear account_id is required.".into(),
            ));
        }
        Ok(())
    }

    pub fn is_ready_to_connect(&self) -> bool {
        self.is_ready_to_connect_default()
    }
}

impl ExternalSourceConfig for LinearSourceConfig {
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
        self.validate()
    }
}

pub trait LinearTransport {
    fn list_issues(
        &self,
        config: &LinearSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<TrackerIssue>, TaskSourceError>;
}

pub struct LiveLinearTransport;

impl LinearTransport for LiveLinearTransport {
    fn list_issues(
        &self,
        config: &LinearSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<TrackerIssue>, TaskSourceError> {
        let limit = filter.limit.unwrap_or(25).clamp(1, 50);
        let tasks = fetch_linear_issues(config.team_key.as_deref(), limit)
            .map_err(|e| TaskSourceError::Transport(e.into_message()))?;
        Ok(tasks
            .into_iter()
            .map(|t| TrackerIssue {
                tracker: crate::github::forge::trackers::TrackerKind::Linear,
                external_id: t.external_id,
                key: t.external_key,
                title: t.title,
                description: t.description,
                status_raw: t.status,
                priority_raw: t.priority,
                labels: t.labels,
                assignee: None,
                url: t.external_url,
                updated_at: t.updated_at,
            })
            .collect())
    }
}

pub struct LinearAdapter<'a> {
    config: Option<LinearSourceConfig>,
    transport: Option<&'a dyn LinearTransport>,
}

impl<'a> LinearAdapter<'a> {
    pub fn new(
        config: Option<LinearSourceConfig>,
        transport: Option<&'a dyn LinearTransport>,
    ) -> Self {
        Self { config, transport }
    }
}

impl Default for LinearAdapter<'static> {
    fn default() -> Self {
        Self {
            config: None,
            transport: Some(&LiveLinearTransport),
        }
    }
}

fn normalize_linear_issue(
    cfg: &LinearSourceConfig,
    issue: &TrackerIssue,
) -> Result<NormalizedExternalTask, TaskSourceError> {
    let key = sanitize_title(&issue.key);
    if key.is_empty() {
        return Err(TaskSourceError::InvalidFilter(
            "Linear issue is missing identifier.".into(),
        ));
    }
    let scope = format!(
        "{}:{}",
        cfg.account_id.trim(),
        cfg.team_key.as_deref().unwrap_or("*")
    );
    let dedup_key = compute_dedup_key(TaskSourceKind::Linear, &scope, &key);
    let title_clean = sanitize_title(&issue.title);
    let snippet_clean = sanitize_snippet(if issue.description.trim().is_empty() {
        &title_clean
    } else {
        &issue.description
    });
    let state = sanitize_title(&issue.status_raw).to_ascii_lowercase();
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
    let external_url = sanitize_external_task_url(&issue.url);

    let provenance = json!({
        "source_kind": "linear",
        "team_key": cfg.team_key.as_deref().unwrap_or(""),
        "issue_key": key,
        "status": state,
        "updated_at": updated_at,
    });

    Ok(NormalizedExternalTask {
        external_id: key,
        source_kind: TaskSourceKind::Linear,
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

impl<'a> TaskSource for LinearAdapter<'a> {
    fn kind(&self) -> TaskSourceKind {
        TaskSourceKind::Linear
    }

    fn availability(&self, config_dir: Option<&Path>) -> SourceAvailability {
        external_source_availability(
            self.config.as_ref(),
            config_dir,
            |c| c.linear,
            &LINEAR_MESSAGES,
        )
    }

    fn fetch_tasks(
        &self,
        _repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        fetch_external_tasks(
            TaskSourceKind::Linear,
            self.config.as_ref(),
            self.transport,
            filter,
            config_dir,
            &LINEAR_MESSAGES,
            |c| c.linear,
            |transport, cfg, filter| transport.list_issues(cfg, filter),
            normalize_linear_issue,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::forge::trackers::parse_linear_issues_response;

    struct MockLinearTransport {
        payload: Vec<u8>,
    }

    impl LinearTransport for MockLinearTransport {
        fn list_issues(
            &self,
            _config: &LinearSourceConfig,
            _filter: &TaskFilter,
        ) -> Result<Vec<TrackerIssue>, TaskSourceError> {
            parse_linear_issues_response(&self.payload)
                .map_err(|e| TaskSourceError::Transport(e.into_message()))
        }
    }

    #[test]
    fn linear_adapter_parses_and_sanitizes_without_sign_in() {
        let fake_sk = concat!("sk-", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0U1v2W3x4");
        let payload = serde_json::json!({
            "data": {
                "issues": {
                    "nodes": [{
                        "id": "lin-1",
                        "identifier": "ENG-12",
                        "title": format!("Sync \u{202E}Linear token {fake_sk}"),
                        "description": "Ensure offline/BYOK adapters remain sign-in free.",
                        "priorityLabel": "High",
                        "url": "https://linear.app/acme/issue/ENG-12",
                        "updatedAt": "2026-11-20T14:00:00Z",
                        "state": { "name": "In Progress", "type": "started" },
                        "assignee": { "name": "Ada" },
                        "labels": { "nodes": [{ "name": "primary" }] }
                    }]
                }
            }
        })
        .to_string()
        .into_bytes();

        let cfg = LinearSourceConfig {
            team_key: Some("ENG".into()),
            account_id: "lin-acct-1".into(),
            enabled: true,
            configured: true,
            consent_at: Some(1_700_000_000),
        };
        let transport = MockLinearTransport { payload };
        let adapter = LinearAdapter::new(Some(cfg), Some(&transport));
        assert_eq!(adapter.availability(None), SourceAvailability::Ready);
        let report = adapter
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .unwrap();
        assert_eq!(report.fetched, 1);
        assert_eq!(report.tasks[0].source_kind, TaskSourceKind::Linear);
        assert_eq!(report.tasks[0].external_id, "ENG-12");
        assert!(!report.tasks[0].title_clean.contains('\u{202E}'));
        assert!(!report.tasks[0].title_clean.contains(fake_sk));
        assert_eq!(
            report.next_cursor.as_ref().unwrap().cursor,
            "2026-11-20T14:00:00Z"
        );
    }
}
