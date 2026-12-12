//! Linear external issue tracker `TaskSource` adapter (100% local / BYOK, zero sign-in).

use super::{
    compute_dedup_key, load_external_sources_config, sanitize_external_task_url, sanitize_snippet,
    sanitize_title, unix_now_secs, NormalizedExternalTask, SourceAvailability, SourceCursor,
    SourceSyncReport, TaskFilter, TaskSource, TaskSourceError, TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    Linear,
    Jira,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerIssue {
    pub tracker: TrackerKind,
    pub external_id: String,
    pub key: String,
    pub title: String,
    pub description: String,
    pub status_raw: String,
    pub priority_raw: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub url: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
struct LinearGraphQlResp {
    #[serde(default)]
    data: Option<LinearData>,
    #[serde(default)]
    errors: Vec<LinearError>,
}

#[derive(Debug, Deserialize)]
struct LinearError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct LinearData {
    issues: LinearIssueConnection,
}

#[derive(Debug, Deserialize)]
struct LinearIssueConnection {
    #[serde(default)]
    nodes: Vec<LinearIssueNode>,
}

#[derive(Debug, Deserialize)]
struct LinearState {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct LinearName {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct LinearLabels {
    #[serde(default)]
    nodes: Vec<LinearName>,
}

#[derive(Debug, Deserialize)]
struct LinearIssueNode {
    id: String,
    identifier: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "priorityLabel", default)]
    priority_label: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    #[serde(default)]
    state: Option<LinearState>,
    #[serde(default)]
    assignee: Option<LinearName>,
    #[serde(default)]
    labels: Option<LinearLabels>,
}

/// Parses a Linear GraphQL `issues` response into normalized [`TrackerIssue`] entries.
pub fn parse_linear_issues_response(bytes: &[u8]) -> Result<Vec<TrackerIssue>, TaskSourceError> {
    let parsed: LinearGraphQlResp = serde_json::from_slice(bytes)
        .map_err(|e| TaskSourceError::Transport(format!("Invalid Linear GraphQL response: {e}")))?;
    if !parsed.errors.is_empty() {
        let joined: Vec<&str> = parsed.errors.iter().map(|e| e.message.as_str()).collect();
        return Err(TaskSourceError::Transport(format!(
            "Linear GraphQL error: {}",
            joined.join("; ")
        )));
    }
    let nodes = parsed.data.map(|d| d.issues.nodes).unwrap_or_default();
    Ok(nodes
        .into_iter()
        .map(|n| {
            let status_raw = n
                .state
                .as_ref()
                .map(|s| {
                    if !s.kind.is_empty() {
                        s.kind.clone()
                    } else {
                        s.name.clone()
                    }
                })
                .unwrap_or_default();
            TrackerIssue {
                tracker: TrackerKind::Linear,
                external_id: n.id,
                key: n.identifier,
                title: n.title,
                description: n.description.unwrap_or_default(),
                status_raw,
                priority_raw: n.priority_label,
                labels: n
                    .labels
                    .map(|l| l.nodes.into_iter().map(|x| x.name).collect())
                    .unwrap_or_default(),
                assignee: n.assignee.map(|a| a.name).filter(|s| !s.is_empty()),
                url: n.url,
                updated_at: n.updated_at,
            }
        })
        .collect())
}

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
        self.enabled && self.configured && self.consent_at.is_some() && self.validate().is_ok()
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
        _config: &LinearSourceConfig,
        _filter: &TaskFilter,
    ) -> Result<Vec<TrackerIssue>, TaskSourceError> {
        Err(TaskSourceError::NeedsSetup(
            "Live Linear HTTP transport requires a host LinearTransport implementation in waylode-experimental."
                .into(),
        ))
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

    fn resolve_config(
        &self,
        config_dir: Option<&Path>,
    ) -> Result<LinearSourceConfig, TaskSourceError> {
        if let Some(cfg) = &self.config {
            return Ok(cfg.clone());
        }
        let file = load_external_sources_config(config_dir)?;
        file.and_then(|c| c.linear).ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Linear is not configured yet. Add account_id and consent in Settings.".into(),
            )
        })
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
        match self.resolve_config(config_dir) {
            Ok(cfg) if !cfg.enabled => SourceAvailability::Disabled {
                reason: "Linear source is disabled in Settings.".into(),
            },
            Ok(cfg) if !cfg.configured || cfg.consent_at.is_none() => {
                SourceAvailability::NeedsSetup {
                    reason: "Linear setup and user consent required before fetching issues.".into(),
                }
            }
            Ok(cfg) => match cfg.validate() {
                Ok(()) => SourceAvailability::Ready,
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
                "Linear adapter is disabled.".into(),
            ));
        }
        if !cfg.configured || cfg.consent_at.is_none() {
            return Err(TaskSourceError::NeedsSetup(
                "Linear adapter requires configuration and explicit consent.".into(),
            ));
        }
        cfg.validate()?;

        let transport = self.transport.ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Linear credentials/transport not configured yet (BYOK token required).".into(),
            )
        })?;
        let issues = transport.list_issues(&cfg, filter)?;
        let mut max_updated = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut tasks = Vec::with_capacity(issues.len());
        for raw in &issues {
            let task = normalize_linear_issue(&cfg, raw)?;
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
            source_kind: TaskSourceKind::Linear.as_str().to_string(),
            account_id: cfg.account_id.clone(),
            cursor,
            updated_at: unix_now_secs(),
        });

        Ok(SourceSyncReport {
            source_kind: TaskSourceKind::Linear,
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
