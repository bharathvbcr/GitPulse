//! Host coordinator for two-way GitHub issue synchronization and the durable outbox.
//!
//! Inbound changes (`state`, `title`, `body`, `labels`) are polled from GitHub
//! and written to `work_issue_sync` as accept/dismiss proposals via
//! `github_sync.observe`, honoring task `locked_fields`.
//!
//! Outbound writes execute only from opt-in, explicitly confirmed `work_outbox`
//! entries after three-way preflight conflict detection. Startup sweeps any
//! interrupted `delivering` entries into `outcome_unknown`, and delivery
//! reconciles remote marker / remote state before ever creating or updating an
//! issue on GitHub.

use super::{is_record_id, query, WorkbenchError, WorkbenchState};
use crate::github::forge::trackers::{
    fetch_jira_issue, fetch_linear_issue, find_jira_issue_by_marker, find_linear_issue_by_marker,
    map_tracker_status, update_jira_issue, update_linear_issue, TrackerIssue,
};
use crate::github::{
    discover_github_remote, execute_outbox_create_issue, execute_outbox_update_issue,
    find_issue_by_marker, outbox_marker, strip_outbox_marker, view_issue, GhMutationOutcome,
    GitHubRepoRef, IssueContent, IssueDetail,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const SWEEP_PAGE_SIZE: usize = 100;
const SWEEP_MAX_PAGES: usize = 10;

/// Supported issue trackers for unified two-way synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncTrackerKind {
    GitHub,
    Linear,
    Jira,
}

impl SyncTrackerKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Linear => "linear",
            Self::Jira => "jira",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self, WorkbenchError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github" => Ok(Self::GitHub),
            "linear" => Ok(Self::Linear),
            "jira" => Ok(Self::Jira),
            other => Err(invalid(format!(
                "tracker_kind must be github, linear, or jira (got {other})"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct TrackerSyncMeta {
    pub sync_id: String,
    pub tracker_kind: SyncTrackerKind,
    pub external_key: String,
    pub external_id: String,
    pub site_base_url: Option<String>,
    pub outbox_seed: Option<Value>,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn ensure_tracker_meta_table(conn: &Connection) -> Result<(), WorkbenchError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_tracker_sync_meta (
            sync_id TEXT PRIMARY KEY REFERENCES work_issue_sync(id) ON DELETE CASCADE,
            tracker_kind TEXT NOT NULL CHECK(tracker_kind IN ('github', 'linear', 'jira')),
            external_key TEXT NOT NULL,
            external_id TEXT NOT NULL,
            site_base_url TEXT,
            outbox_seed_json TEXT,
            updated_at INTEGER NOT NULL
        );",
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
}

fn upsert_tracker_meta(conn: &Connection, meta: &TrackerSyncMeta) -> Result<(), WorkbenchError> {
    ensure_tracker_meta_table(conn)?;
    let seed_json = meta.outbox_seed.as_ref().map(|v| v.to_string());
    conn.execute(
        "INSERT INTO host_tracker_sync_meta
            (sync_id, tracker_kind, external_key, external_id, site_base_url, outbox_seed_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(sync_id) DO UPDATE SET
            tracker_kind = excluded.tracker_kind,
            external_key = excluded.external_key,
            external_id = excluded.external_id,
            site_base_url = COALESCE(excluded.site_base_url, host_tracker_sync_meta.site_base_url),
            outbox_seed_json = COALESCE(excluded.outbox_seed_json, host_tracker_sync_meta.outbox_seed_json),
            updated_at = excluded.updated_at",
        params![
            meta.sync_id,
            meta.tracker_kind.as_str(),
            meta.external_key,
            meta.external_id,
            meta.site_base_url,
            seed_json,
            now_unix_secs(),
        ],
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    Ok(())
}

fn load_tracker_meta_by_sync_id(
    conn: &Connection,
    sync_id: &str,
) -> Result<Option<TrackerSyncMeta>, WorkbenchError> {
    ensure_tracker_meta_table(conn)?;
    let row = conn
        .query_row(
            "SELECT sync_id, tracker_kind, external_key, external_id, site_base_url, outbox_seed_json
             FROM host_tracker_sync_meta WHERE sync_id = ?1",
            [sync_id],
            |r| {
                let kind_str: String = r.get(1)?;
                let seed_raw: Option<String> = r.get(5)?;
                Ok((
                    r.get::<_, String>(0)?,
                    kind_str,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    seed_raw,
                ))
            },
        )
        .optional()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    match row {
        None => Ok(None),
        Some((sync_id, kind_str, external_key, external_id, site_base_url, seed_raw)) => {
            let tracker_kind = SyncTrackerKind::parse(&kind_str)?;
            let outbox_seed = seed_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            Ok(Some(TrackerSyncMeta {
                sync_id,
                tracker_kind,
                external_key,
                external_id,
                site_base_url,
                outbox_seed,
            }))
        }
    }
}

fn load_tracker_meta_by_task_id(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<TrackerSyncMeta>, WorkbenchError> {
    ensure_tracker_meta_table(conn)?;
    let sync_id: Option<String> = conn
        .query_row(
            "SELECT id FROM work_issue_sync WHERE task_id = ?1",
            [task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    match sync_id {
        Some(id) => load_tracker_meta_by_sync_id(conn, &id),
        None => Ok(None),
    }
}

fn sanitize_slug_segment(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean
    }
}

fn deterministic_positive_number(key: &str) -> u64 {
    if let Some((_, tail)) = key.rsplit_once('-') {
        if let Ok(n) = tail.parse::<u64>() {
            if n >= 1 {
                return n;
            }
        }
    }
    let mut hash: u64 = 14695981039346656037;
    for b in key.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    (hash % 2_000_000_000) + 1
}

/// Derives a `dc-store`-compatible `(repo_slug, issue_number)` pair for non-GitHub trackers.
fn derive_tracker_slug_and_number(
    kind: SyncTrackerKind,
    external_key: &str,
    external_id: &str,
) -> (String, u64) {
    let prefix = external_key
        .split_once('-')
        .map(|(team, _)| team)
        .unwrap_or("issues");
    let repo = sanitize_slug_segment(prefix, "issues");
    let slug = format!("{}/{repo}", kind.as_str());
    let key_for_num = if !external_key.trim().is_empty() {
        external_key.trim()
    } else {
        external_id.trim()
    };
    let num = deterministic_positive_number(key_for_num);
    (slug, num)
}

fn extract_origin_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?;
    let mut origin = format!("{}://{host}", parsed.scheme());
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Some(origin)
}

fn enrich_sync_item(conn: &Connection, item: &mut Value) -> Result<(), WorkbenchError> {
    let Some(obj) = item.as_object_mut() else {
        return Ok(());
    };
    let sync_id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let repo_slug = obj
        .get("repo_slug")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let issue_number = obj.get("issue_number").and_then(Value::as_u64).unwrap_or(0);
    let meta = if !sync_id.is_empty() {
        load_tracker_meta_by_sync_id(conn, &sync_id)?
    } else {
        None
    };
    match meta {
        Some(m) => {
            obj.insert("tracker_kind".into(), json!(m.tracker_kind.as_str()));
            obj.insert("external_key".into(), json!(m.external_key));
            obj.insert("external_id".into(), json!(m.external_id));
            obj.insert(
                "site_base_url".into(),
                m.site_base_url.map(Value::String).unwrap_or(Value::Null),
            );
            obj.insert(
                "outbox_seed".into(),
                m.outbox_seed.unwrap_or(Value::Null),
            );
        }
        None => {
            obj.insert("tracker_kind".into(), json!("github"));
            obj.insert("external_key".into(), json!(format!("#{issue_number}")));
            obj.insert(
                "external_id".into(),
                json!(format!("{repo_slug}#{issue_number}")),
            );
            obj.insert("site_base_url".into(), Value::Null);
            obj.insert("outbox_seed".into(), Value::Null);
        }
    }
    Ok(())
}

fn enrich_outbox_object(conn: &Connection, item: &mut Value) -> Result<(), WorkbenchError> {
    let Some(obj) = item.as_object_mut() else {
        return Ok(());
    };
    let sync_id = obj
        .get("sync_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let task_id = obj
        .get("task_id")
        .and_then(Value::as_str)
        .or_else(|| obj.get("payload").and_then(|p| p.get("task_id")).and_then(Value::as_str))
        .map(ToOwned::to_owned);
    let repo_slug = obj
        .get("repo_slug")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let issue_number = obj
        .get("issue_number")
        .and_then(Value::as_u64)
        .or_else(|| {
            obj.get("payload")
                .and_then(|p| p.get("issue_number"))
                .and_then(Value::as_u64)
        });

    let meta = if let Some(ref sid) = sync_id {
        load_tracker_meta_by_sync_id(conn, sid)?
    } else if let Some(ref tid) = task_id {
        load_tracker_meta_by_task_id(conn, tid)?
    } else {
        None
    };

    match meta {
        Some(m) => {
            obj.insert("tracker_kind".into(), json!(m.tracker_kind.as_str()));
            obj.insert("external_key".into(), json!(m.external_key));
            obj.insert("external_id".into(), json!(m.external_id));
            obj.insert(
                "site_base_url".into(),
                m.site_base_url.map(Value::String).unwrap_or(Value::Null),
            );
        }
        None => {
            let inferred_kind = if repo_slug.starts_with("linear/") {
                "linear"
            } else if repo_slug.starts_with("jira/") {
                "jira"
            } else {
                "github"
            };
            obj.insert("tracker_kind".into(), json!(inferred_kind));
            let ext_key = issue_number.map(|n| format!("#{n}"));
            let ext_id = issue_number.map(|n| format!("{repo_slug}#{n}"));
            obj.insert(
                "external_key".into(),
                ext_key.map(Value::String).unwrap_or(Value::Null),
            );
            obj.insert(
                "external_id".into(),
                ext_id.map(Value::String).unwrap_or(Value::Null),
            );
            obj.insert("site_base_url".into(), Value::Null);
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new("invalid_input", message)
}

fn parse_object(raw_input: &str, name: &str) -> Result<Map<String, Value>, WorkbenchError> {
    let value: Value = serde_json::from_str(raw_input).map_err(|e| invalid(e.to_string()))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| invalid(format!("{name} must be a JSON object")))
}

fn check_allowed_keys(
    obj: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), WorkbenchError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("unexpected field {key} in {context}")));
        }
    }
    Ok(())
}

fn required_string<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, WorkbenchError> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

fn sanitize_req_part(part: &str) -> String {
    part.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn scoped_request_id(base: &str, revision: i64, step: &str) -> String {
    let clean_step = sanitize_req_part(step);
    let suffix = format!("-r{revision}-{clean_step}");
    let max_base = 128usize.saturating_sub(suffix.len());
    let mut prefix: String = sanitize_req_part(base).chars().take(max_base).collect();
    if prefix.is_empty() {
        prefix.push_str("host");
    }
    format!("{prefix}{suffix}")
}

/// Abstracts GitHub CLI issue transport so host state-machine logic can be
/// exercised deterministically in unit tests without spawning `gh`.
pub(super) trait IssueTransport {
    fn resolve_remote(
        &self,
        repo_path: &str,
        expected_slug: &str,
    ) -> Result<GitHubRepoRef, WorkbenchError>;

    fn view_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        number: u64,
    ) -> Result<IssueDetail, WorkbenchError>;

    fn find_issue_by_marker(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        idempotency_key: &str,
    ) -> Result<Option<IssueDetail>, WorkbenchError>;

    fn create_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        content: IssueContent<'_>,
        idempotency_key: &str,
    ) -> GhMutationOutcome;

    fn update_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        number: u64,
        fields: &[String],
        content: IssueContent<'_>,
        current_remote: Option<&IssueDetail>,
    ) -> GhMutationOutcome;
}

struct GhCliTransport;

impl IssueTransport for GhCliTransport {
    fn resolve_remote(
        &self,
        repo_path: &str,
        expected_slug: &str,
    ) -> Result<GitHubRepoRef, WorkbenchError> {
        let remote = discover_github_remote(repo_path)
            .map_err(|e| WorkbenchError::new("github_unavailable", e.into_message()))?
            .ok_or_else(|| {
                WorkbenchError::new(
                    "not_github_remote",
                    format!("No GitHub remote configured in {repo_path}"),
                )
            })?;
        if !remote.slug().eq_ignore_ascii_case(expected_slug) {
            return Err(WorkbenchError::new(
                "repository_mismatch",
                format!(
                    "Checkout remote {} does not match linked GitHub repository {}",
                    remote.slug(),
                    expected_slug
                ),
            ));
        }
        Ok(remote)
    }

    fn view_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        number: u64,
    ) -> Result<IssueDetail, WorkbenchError> {
        view_issue(repo_path, remote, number)
            .map_err(|e| WorkbenchError::new("github_unavailable", e.into_message()))
    }

    fn find_issue_by_marker(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        idempotency_key: &str,
    ) -> Result<Option<IssueDetail>, WorkbenchError> {
        find_issue_by_marker(repo_path, remote, idempotency_key)
            .map_err(|e| WorkbenchError::new("github_unavailable", e.into_message()))
    }

    fn create_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        content: IssueContent<'_>,
        idempotency_key: &str,
    ) -> GhMutationOutcome {
        execute_outbox_create_issue(repo_path, remote, content, idempotency_key)
    }

    fn update_issue(
        &self,
        repo_path: &str,
        remote: &GitHubRepoRef,
        number: u64,
        fields: &[String],
        content: IssueContent<'_>,
        current_remote: Option<&IssueDetail>,
    ) -> GhMutationOutcome {
        execute_outbox_update_issue(repo_path, remote, number, fields, content, current_remote)
    }
}

/// Converts a fetched [`IssueDetail`] into the exact 5-key `remote` snapshot
/// object accepted by `dc-store`'s `IssueSnapshot::from_json`.
fn remote_snapshot_json(detail: &IssueDetail) -> Value {
    let updated_at = if detail.updated_at.trim().is_empty() {
        Value::Null
    } else {
        json!(detail.updated_at)
    };
    json!({
        "title": detail.title,
        "body": strip_outbox_marker(&detail.body),
        "state": detail.state,
        "labels": detail.labels,
        "updated_at": updated_at,
    })
}

/// Converts a [`TrackerIssue`] from Linear or Jira into the shared [`IssueDetail`]
/// snapshot shape used by the host sync and outbox state machines.
fn tracker_issue_to_detail(issue: TrackerIssue, fallback_number: u64) -> IssueDetail {
    let mapped_status = map_tracker_status(&issue.status_raw);
    let state = if mapped_status == "done" {
        "closed"
    } else {
        "open"
    };
    let number = deterministic_positive_number(&issue.key).max(fallback_number);
    IssueDetail {
        number,
        title: issue.title,
        body: issue.description,
        state: state.to_string(),
        url: issue.url,
        labels: issue.labels,
        updated_at: issue.updated_at,
    }
}

fn classify_tracker_http_error(
    status: Option<u16>,
    message: String,
) -> GhMutationOutcome {
    match status {
        None => GhMutationOutcome::Uncertain { message },
        Some(429 | 500..=599) => GhMutationOutcome::DefinitiveFailure {
            message,
            retryable: true,
        },
        Some(_) => GhMutationOutcome::DefinitiveFailure {
            message,
            retryable: false,
        },
    }
}

/// Tracker-agnostic transport interface for Linear GraphQL and Jira REST v3
/// following the same pattern as [`IssueTransport`].
pub(super) trait TrackerTransport {
    fn view_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
    ) -> Result<IssueDetail, WorkbenchError>;

    fn find_issue_by_marker(
        &self,
        meta: &TrackerSyncMeta,
        idempotency_key: &str,
        fallback_number: u64,
    ) -> Result<Option<IssueDetail>, WorkbenchError>;

    fn update_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
        fields: &[String],
        content: IssueContent<'_>,
    ) -> GhMutationOutcome;
}

struct LinearTransport;

impl TrackerTransport for LinearTransport {
    fn view_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
    ) -> Result<IssueDetail, WorkbenchError> {
        let issue_ref = if !meta.external_id.trim().is_empty() {
            meta.external_id.as_str()
        } else {
            meta.external_key.as_str()
        };
        let (_, issue) = fetch_linear_issue(issue_ref)
            .map_err(|e| WorkbenchError::new("tracker_unavailable", e.into_message()))?;
        Ok(tracker_issue_to_detail(issue, fallback_number))
    }

    fn find_issue_by_marker(
        &self,
        _meta: &TrackerSyncMeta,
        idempotency_key: &str,
        fallback_number: u64,
    ) -> Result<Option<IssueDetail>, WorkbenchError> {
        let marker = outbox_marker(idempotency_key);
        let found = find_linear_issue_by_marker(&marker)
            .map_err(|e| WorkbenchError::new("tracker_unavailable", e.into_message()))?;
        Ok(found.map(|i| tracker_issue_to_detail(i, fallback_number)))
    }

    fn update_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
        fields: &[String],
        content: IssueContent<'_>,
    ) -> GhMutationOutcome {
        let issue_id = if !meta.external_id.trim().is_empty() {
            meta.external_id.as_str()
        } else {
            meta.external_key.as_str()
        };
        match update_linear_issue(issue_id, fields, content.title, content.body) {
            Ok((_, issue)) => {
                GhMutationOutcome::Applied(tracker_issue_to_detail(issue, fallback_number))
            }
            Err((status, msg)) => classify_tracker_http_error(status, msg),
        }
    }
}

struct JiraTransport;

impl JiraTransport {
    fn site_url<'a>(&self, meta: &'a TrackerSyncMeta) -> Result<&'a str, WorkbenchError> {
        meta.site_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WorkbenchError::new(
                    "invalid_state",
                    "Jira sync link is missing site_base_url",
                )
            })
    }
}

impl TrackerTransport for JiraTransport {
    fn view_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
    ) -> Result<IssueDetail, WorkbenchError> {
        let site_url = self.site_url(meta)?;
        let key = if !meta.external_key.trim().is_empty() {
            meta.external_key.as_str()
        } else {
            meta.external_id.as_str()
        };
        let (_, issue) = fetch_jira_issue(site_url, key)
            .map_err(|e| WorkbenchError::new("tracker_unavailable", e.into_message()))?;
        Ok(tracker_issue_to_detail(issue, fallback_number))
    }

    fn find_issue_by_marker(
        &self,
        meta: &TrackerSyncMeta,
        idempotency_key: &str,
        fallback_number: u64,
    ) -> Result<Option<IssueDetail>, WorkbenchError> {
        let site_url = self.site_url(meta)?;
        let marker = outbox_marker(idempotency_key);
        let found = find_jira_issue_by_marker(site_url, &marker)
            .map_err(|e| WorkbenchError::new("tracker_unavailable", e.into_message()))?;
        Ok(found.map(|i| tracker_issue_to_detail(i, fallback_number)))
    }

    fn update_issue(
        &self,
        meta: &TrackerSyncMeta,
        fallback_number: u64,
        fields: &[String],
        content: IssueContent<'_>,
    ) -> GhMutationOutcome {
        let site_url = match self.site_url(meta) {
            Ok(url) => url,
            Err(err) => {
                return GhMutationOutcome::DefinitiveFailure {
                    message: err.message,
                    retryable: false,
                };
            }
        };
        let key = if !meta.external_key.trim().is_empty() {
            meta.external_key.as_str()
        } else {
            meta.external_id.as_str()
        };
        match update_jira_issue(site_url, key, fields, content.title, content.body, content.labels)
        {
            Ok((_, issue)) => {
                GhMutationOutcome::Applied(tracker_issue_to_detail(issue, fallback_number))
            }
            Err((status, msg)) => classify_tracker_http_error(status, msg),
        }
    }
}

/// Host coordinator for `github_sync.link` supporting GitHub, Linear, and Jira links.
pub(super) fn link(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "github_sync.link")?;
    let tracker_kind = match top.get("tracker_kind").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => SyncTrackerKind::parse(raw)?,
        _ => SyncTrackerKind::GitHub,
    };
    let external_key = top
        .get("external_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let external_id = top
        .get("external_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let issue_url = top
        .get("issue_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let site_base_url = top
        .get("site_base_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| issue_url.as_deref().and_then(extract_origin_url));
    let outbox_seed = top.get("outbox_seed").filter(|v| !v.is_null()).cloned();

    let mut store_payload = Map::new();
    for key in [
        "request_id",
        "id",
        "expected_revision",
        "task_id",
        "repo_slug",
        "issue_number",
        "issue_url",
        "outbound_opt_in",
        "last_seen",
    ] {
        if let Some(val) = top.get(key) {
            store_payload.insert(key.to_string(), val.clone());
        }
    }

    if tracker_kind != SyncTrackerKind::GitHub {
        let key_str = external_key.as_deref().unwrap_or_default();
        let id_str = external_id.as_deref().unwrap_or(key_str);
        if key_str.is_empty() && id_str.is_empty() {
            return Err(invalid(
                "linear and jira sync links require external_key or external_id",
            ));
        }
        let (derived_slug, derived_num) =
            derive_tracker_slug_and_number(tracker_kind, key_str, id_str);
        let has_slug = store_payload
            .get("repo_slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_slug {
            store_payload.insert("repo_slug".into(), json!(derived_slug));
        }
        let has_num = store_payload
            .get("issue_number")
            .and_then(Value::as_u64)
            .is_some_and(|n| n >= 1);
        if !has_num {
            store_payload.insert("issue_number".into(), json!(derived_num));
        }
    }

    state.with_store(|store| {
        let mut resp = query(store, "github_sync.link", &Value::Object(store_payload).to_string())?;
        if let Some(item) = resp.get_mut("item") {
            let sync_id = item["id"].as_str().unwrap_or_default().to_string();
            let repo_slug = item["repo_slug"].as_str().unwrap_or_default().to_string();
            let issue_number = item["issue_number"].as_u64().unwrap_or(0);
            if !sync_id.is_empty() {
                let resolved_key = external_key.unwrap_or_else(|| format!("#{issue_number}"));
                let resolved_id = external_id
                    .unwrap_or_else(|| format!("{repo_slug}#{issue_number}"));
                let meta = TrackerSyncMeta {
                    sync_id,
                    tracker_kind,
                    external_key: resolved_key,
                    external_id: resolved_id,
                    site_base_url,
                    outbox_seed,
                };
                upsert_tracker_meta(store.connection(), &meta)?;
                enrich_sync_item(store.connection(), item)?;
            }
        }
        Ok(resp)
    })
}

pub(super) fn get_sync(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "github_sync.get", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_sync_item(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn list_sync(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    let mut top = parse_object(raw_input, "github_sync.list")?;
    let tracker_filter = match top.remove("tracker_kind") {
        Some(Value::String(raw)) if !raw.trim().is_empty() => Some(SyncTrackerKind::parse(&raw)?),
        Some(Value::Null) | None => None,
        _ => return Err(invalid("tracker_kind must be a string")),
    };
    state.with_store(|store| {
        let mut resp = query(store, "github_sync.list", &Value::Object(top).to_string())?;
        if let Some(items) = resp.get_mut("items").and_then(Value::as_array_mut) {
            for item in items.iter_mut() {
                enrich_sync_item(store.connection(), item)?;
            }
            if let Some(kind) = tracker_filter {
                items.retain(|item| item["tracker_kind"].as_str() == Some(kind.as_str()));
                let count = items.len();
                resp["total"] = json!(count);
            }
        }
        Ok(resp)
    })
}

pub(super) fn accept(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "github_sync.accept", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_sync_item(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn dismiss(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "github_sync.dismiss", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_sync_item(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn outbox_preview(
    state: &WorkbenchState,
    raw_input: &str,
) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "outbox.preview", raw_input)?;
        if let Some(preview) = resp.get_mut("preview") {
            enrich_outbox_object(store.connection(), preview)?;
        }
        Ok(resp)
    })
}

pub(super) fn outbox_enqueue(
    state: &WorkbenchState,
    raw_input: &str,
) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "outbox.enqueue", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_outbox_object(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn outbox_get(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "outbox.get", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_outbox_object(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn outbox_list(
    state: &WorkbenchState,
    raw_input: &str,
) -> Result<Value, WorkbenchError> {
    let mut top = parse_object(raw_input, "outbox.list")?;
    let tracker_filter = match top.remove("tracker_kind") {
        Some(Value::String(raw)) if !raw.trim().is_empty() => Some(SyncTrackerKind::parse(&raw)?),
        Some(Value::Null) | None => None,
        _ => return Err(invalid("tracker_kind must be a string")),
    };
    state.with_store(|store| {
        let mut resp = query(store, "outbox.list", &Value::Object(top).to_string())?;
        if let Some(items) = resp.get_mut("items").and_then(Value::as_array_mut) {
            for item in items.iter_mut() {
                enrich_outbox_object(store.connection(), item)?;
            }
            if let Some(kind) = tracker_filter {
                items.retain(|item| item["tracker_kind"].as_str() == Some(kind.as_str()));
                let count = items.len();
                resp["total"] = json!(count);
            }
        }
        Ok(resp)
    })
}

pub(super) fn outbox_cancel(
    state: &WorkbenchState,
    raw_input: &str,
) -> Result<Value, WorkbenchError> {
    state.with_store(|store| {
        let mut resp = query(store, "outbox.cancel", raw_input)?;
        if let Some(item) = resp.get_mut("item") {
            enrich_outbox_object(store.connection(), item)?;
        }
        Ok(resp)
    })
}

/// Host coordinator for `github_sync.poll`.
///
/// Dispatches to GitHub (`GhCliTransport`), Linear (`LinearTransport`), or Jira
/// (`JiraTransport`) based on the sync link's `tracker_kind`, then records any
/// inbound delta as an accept/dismiss proposal on `work_issue_sync`.
pub(super) fn poll(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "github_sync.poll")?;
    let mut get_req = Map::new();
    if let Some(id) = top
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        get_req.insert("id".into(), json!(id));
    } else if let Some(tid) = top
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        get_req.insert("task_id".into(), json!(tid));
    } else if let (Some(slug), Some(num)) = (
        top.get("repo_slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        top.get("issue_number")
            .and_then(Value::as_u64)
            .filter(|n| *n >= 1),
    ) {
        get_req.insert("repo_slug".into(), json!(slug));
        get_req.insert("issue_number".into(), json!(num));
    }

    let meta = if !get_req.is_empty() {
        state.with_store(|store| {
            let doc = query(store, "github_sync.get", &Value::Object(get_req).to_string())?;
            let sid = doc["item"]["id"].as_str().unwrap_or_default();
            if sid.is_empty() {
                Ok(None)
            } else {
                load_tracker_meta_by_sync_id(store.connection(), sid)
            }
        })?
    } else {
        None
    };

    let mut resp = match meta.as_ref().map(|m| m.tracker_kind) {
        Some(SyncTrackerKind::Linear) => poll_tracker_with(state, raw_input, &LinearTransport)?,
        Some(SyncTrackerKind::Jira) => poll_tracker_with(state, raw_input, &JiraTransport)?,
        _ => poll_with(state, raw_input, &GhCliTransport)?,
    };
    state.with_store(|store| {
        if let Some(item) = resp.get_mut("item") {
            enrich_sync_item(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn poll_tracker_with(
    state: &WorkbenchState,
    raw_input: &str,
    transport: &dyn TrackerTransport,
) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "github_sync.poll")?;
    check_allowed_keys(
        &top,
        &[
            "id",
            "task_id",
            "repo_slug",
            "issue_number",
            "repo_path",
            "request_id",
        ],
        "github_sync.poll",
    )?;
    let request_id = required_string(&top, "request_id")?;

    let mut get_req = Map::new();
    if let Some(id) = top
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_record_id(id) {
            return Err(invalid("invalid sync link id"));
        }
        get_req.insert("id".into(), json!(id));
    } else if let Some(tid) = top
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_record_id(tid) {
            return Err(invalid("invalid task_id"));
        }
        get_req.insert("task_id".into(), json!(tid));
    } else if let (Some(slug), Some(num)) = (
        top.get("repo_slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        top.get("issue_number")
            .and_then(Value::as_u64)
            .filter(|n| *n >= 1),
    ) {
        get_req.insert("repo_slug".into(), json!(slug));
        get_req.insert("issue_number".into(), json!(num));
    } else {
        return Err(invalid(
            "github_sync.poll requires id, task_id, or (repo_slug, issue_number)",
        ));
    }

    let (sync_id, revision, issue_number, meta) = state.with_store(|store| {
        let sync_doc = query(
            store,
            "github_sync.get",
            &Value::Object(get_req).to_string(),
        )?;
        let item = &sync_doc["item"];
        let sync_id = item["id"]
            .as_str()
            .ok_or_else(|| WorkbenchError::new("protocol_error", "github_sync.get omitted id"))?
            .to_string();
        let revision = item["revision"].as_i64().ok_or_else(|| {
            WorkbenchError::new("protocol_error", "github_sync.get omitted revision")
        })?;
        let issue_number = item["issue_number"].as_u64().unwrap_or(1);
        let meta = load_tracker_meta_by_sync_id(store.connection(), &sync_id)?.ok_or_else(|| {
            WorkbenchError::new(
                "invalid_state",
                "tracker sync link is missing external tracker metadata",
            )
        })?;
        Ok((sync_id, revision, issue_number, meta))
    })?;

    let detail = transport.view_issue(&meta, issue_number)?;
    let observe_req = json!({
        "id": sync_id,
        "request_id": request_id,
        "expected_revision": revision,
        "remote": remote_snapshot_json(&detail),
    });
    state.with_store(|store| {
        let mut resp = query(store, "github_sync.observe", &observe_req.to_string())?;
        if let Some(item) = resp.get_mut("item") {
            enrich_sync_item(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn poll_with(
    state: &WorkbenchState,
    raw_input: &str,
    transport: &dyn IssueTransport,
) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "github_sync.poll")?;
    check_allowed_keys(
        &top,
        &[
            "id",
            "task_id",
            "repo_slug",
            "issue_number",
            "repo_path",
            "request_id",
        ],
        "github_sync.poll",
    )?;
    let repo_path = required_string(&top, "repo_path")?;
    let request_id = required_string(&top, "request_id")?;

    let mut get_req = Map::new();
    if let Some(id) = top
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_record_id(id) {
            return Err(invalid("invalid sync link id"));
        }
        get_req.insert("id".into(), json!(id));
    } else if let Some(tid) = top
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_record_id(tid) {
            return Err(invalid("invalid task_id"));
        }
        get_req.insert("task_id".into(), json!(tid));
    } else if let (Some(slug), Some(num)) = (
        top.get("repo_slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        top.get("issue_number")
            .and_then(Value::as_u64)
            .filter(|n| *n >= 1),
    ) {
        get_req.insert("repo_slug".into(), json!(slug));
        get_req.insert("issue_number".into(), json!(num));
    } else {
        return Err(invalid(
            "github_sync.poll requires id, task_id, or (repo_slug, issue_number)",
        ));
    }

    let sync_doc = state.with_store(|store| {
        query(
            store,
            "github_sync.get",
            &Value::Object(get_req).to_string(),
        )
    })?;
    let item = &sync_doc["item"];
    let sync_id = item["id"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "github_sync.get omitted id"))?;
    let revision = item["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "github_sync.get omitted revision"))?;
    let repo_slug = item["repo_slug"].as_str().ok_or_else(|| {
        WorkbenchError::new("protocol_error", "github_sync.get omitted repo_slug")
    })?;
    let issue_number = item["issue_number"]
        .as_u64()
        .filter(|n| *n >= 1)
        .ok_or_else(|| {
            WorkbenchError::new(
                "protocol_error",
                "github_sync.get omitted valid issue_number",
            )
        })?;

    let remote = transport.resolve_remote(repo_path, repo_slug)?;
    let detail = transport.view_issue(repo_path, &remote, issue_number)?;

    let observe_req = json!({
        "id": sync_id,
        "request_id": request_id,
        "expected_revision": revision,
        "remote": remote_snapshot_json(&detail),
    });
    state.with_store(|store| query(store, "github_sync.observe", &observe_req.to_string()))
}

/// Startup reconciliation: moves any `delivering` outbox entries left open
/// across a process restart into `outcome_unknown` so delivery reconciles with
/// GitHub before retrying.
pub(super) fn sweep_delivering_on_startup(state: &WorkbenchState) -> usize {
    let mut candidates: Vec<(String, i64)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;

    for _ in 0..SWEEP_MAX_PAGES {
        let mut input = json!({ "state": "delivering", "limit": SWEEP_PAGE_SIZE });
        if let Some(ref next) = cursor {
            input["cursor"] = json!(next);
        }
        let page = match state.with_store(|store| query(store, "outbox.list", &input.to_string())) {
            Ok(page) => page,
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "outbox startup sweep could not list delivering rows: {}: {}",
                    error.code,
                    error.message
                );
                break;
            }
        };
        for item in page["items"].as_array().into_iter().flatten() {
            if let (Some(id), Some(revision)) = (item["id"].as_str(), item["revision"].as_i64()) {
                if seen.insert(id.to_owned()) {
                    candidates.push((id.to_owned(), revision));
                }
            }
        }
        match page["next_cursor"].as_str() {
            Some(next) if page["has_more"] == true => cursor = Some(next.to_owned()),
            _ => break,
        }
    }

    let mut transitioned = 0;
    for (id, revision) in candidates {
        let req = json!({
            "id": id,
            "request_id": scoped_request_id("host-outbox-restart", revision, &id),
            "expected_revision": revision,
        });
        match state.with_store(|store| query(store, "outbox.sweep_restart", &req.to_string())) {
            Ok(resp) if resp["item"]["state"] == "outcome_unknown" => transitioned += 1,
            Ok(_) => {}
            Err(error) if matches!(error.code.as_str(), "invalid_state" | "revision_conflict") => {}
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "outbox startup sweep skipped {id}: {}: {}",
                    error.code,
                    error.message
                );
            }
        }
    }
    transitioned
}

fn string_vec(val: &Value) -> Vec<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect()
}

/// Host coordinator for `outbox.deliver`.
///
/// Dispatches to GitHub (`GhCliTransport`), Linear (`LinearTransport`), or Jira
/// (`JiraTransport`) based on the linked tracker kind while enforcing opt-in,
/// explicit confirmation, `outcome_unknown` preflight reconciliation, 3-way
/// conflict refusal, durable transitions, and restart idempotency.
pub(super) fn deliver(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "outbox.deliver")?;
    let id = required_string(&top, "id")?;
    let meta = state.with_store(|store| {
        let doc = query(store, "outbox.get", &json!({ "id": id }).to_string())?;
        let item = &doc["item"];
        if let Some(sync_id) = item["sync_id"].as_str() {
            load_tracker_meta_by_sync_id(store.connection(), sync_id)
        } else if let Some(task_id) = item["task_id"].as_str() {
            load_tracker_meta_by_task_id(store.connection(), task_id)
        } else {
            Ok(None)
        }
    })?;

    let mut resp = match meta.as_ref().map(|m| m.tracker_kind) {
        Some(SyncTrackerKind::Linear) => deliver_tracker_with(state, raw_input, &LinearTransport)?,
        Some(SyncTrackerKind::Jira) => deliver_tracker_with(state, raw_input, &JiraTransport)?,
        _ => deliver_with(state, raw_input, &GhCliTransport)?,
    };
    state.with_store(|store| {
        if let Some(item) = resp.get_mut("item") {
            enrich_outbox_object(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn deliver_tracker_with(
    state: &WorkbenchState,
    raw_input: &str,
    transport: &dyn TrackerTransport,
) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "outbox.deliver")?;
    check_allowed_keys(&top, &["id", "repo_path", "request_id"], "outbox.deliver")?;
    let id = required_string(&top, "id")?;
    if !is_record_id(id) {
        return Err(invalid("invalid outbox id"));
    }
    let request_id = required_string(&top, "request_id")?;

    let (initial_doc, meta) = state.with_store(|store| {
        let doc = query(store, "outbox.get", &json!({ "id": id }).to_string())?;
        let item = &doc["item"];
        let meta = if let Some(sync_id) = item["sync_id"].as_str() {
            load_tracker_meta_by_sync_id(store.connection(), sync_id)?
        } else if let Some(task_id) = item["task_id"].as_str() {
            load_tracker_meta_by_task_id(store.connection(), task_id)?
        } else {
            None
        }
        .ok_or_else(|| {
            WorkbenchError::new(
                "invalid_state",
                "outbox entry is missing external tracker metadata",
            )
        })?;
        Ok((doc, meta))
    })?;

    let entry = &initial_doc["item"];
    if entry["outbound_opt_in"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "outbound_disabled",
            "outbound tracker writes require repository/link outbound opt-in",
        ));
    }
    if entry["confirmed"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "confirmation_required",
            "outbound tracker write requires explicit confirmation",
        ));
    }
    let has_digest = entry["payload_digest"]
        .as_str()
        .map(str::trim)
        .is_some_and(|d| !d.is_empty());
    if !has_digest {
        return Err(WorkbenchError::new(
            "invalid_state",
            "outbox entry is missing payload_digest",
        ));
    }

    let current_state = entry["state"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted state"))?;
    match current_state {
        "delivered" => return Ok(initial_doc),
        "conflict" => {
            return Err(WorkbenchError::new(
                "conflict",
                "outbox entry has an unresolved 3-way conflict",
            ))
        }
        "delivering" => {
            return Err(WorkbenchError::new(
                "in_flight",
                "outbox entry is already delivering; restart recovery must run first if a previous process died",
            ))
        }
        "pending" | "outcome_unknown" => {}
        other => {
            return Err(WorkbenchError::new(
                "invalid_state",
                format!("cannot deliver outbox entry in state {other}"),
            ))
        }
    }

    let mut revision = entry["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted revision"))?;
    let op = entry["op"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted op"))?;
    let idempotency_key = entry["idempotency_key"].as_str().ok_or_else(|| {
        WorkbenchError::new("protocol_error", "outbox.get omitted idempotency_key")
    })?;
    let issue_number = entry["issue_number"]
        .as_u64()
        .or_else(|| entry["payload"]["issue_number"].as_u64())
        .unwrap_or(1);

    if current_state == "outcome_unknown" && op == "create_issue" {
        let found = transport.find_issue_by_marker(&meta, idempotency_key, issue_number)?;
        let preflight_req = match found {
            Some(ref detail) => json!({
                "id": id,
                "request_id": scoped_request_id(request_id, revision, "preflight"),
                "expected_revision": revision,
                "matched_remote": true,
                "issue_number": detail.number,
                "issue_url": detail.url,
                "remote": remote_snapshot_json(detail),
            }),
            None => json!({
                "id": id,
                "request_id": scoped_request_id(request_id, revision, "preflight"),
                "expected_revision": revision,
                "matched_remote": false,
            }),
        };
        let preflight_resp = state
            .with_store(|store| query(store, "outbox.preflight", &preflight_req.to_string()))?;
        if preflight_resp["item"]["state"] == "delivered" {
            return Ok(preflight_resp);
        }
        revision = preflight_resp["item"]["revision"].as_i64().ok_or_else(|| {
            WorkbenchError::new("protocol_error", "outbox.preflight omitted revision")
        })?;
    } else if op == "update_issue" {
        let detail = transport.view_issue(&meta, issue_number)?;
        let preflight_req = json!({
            "id": id,
            "request_id": scoped_request_id(request_id, revision, "preflight"),
            "expected_revision": revision,
            "issue_number": issue_number,
            "issue_url": detail.url,
            "remote": remote_snapshot_json(&detail),
        });
        let preflight_resp = state
            .with_store(|store| query(store, "outbox.preflight", &preflight_req.to_string()))?;
        let next_state = preflight_resp["item"]["state"].as_str().unwrap_or_default();
        if matches!(next_state, "delivered" | "conflict") {
            return Ok(preflight_resp);
        }
        revision = preflight_resp["item"]["revision"].as_i64().ok_or_else(|| {
            WorkbenchError::new("protocol_error", "outbox.preflight omitted revision")
        })?;
    }

    let claim_resp = state.with_store(|store| {
        query(
            store,
            "outbox.claim",
            &json!({
                "id": id,
                "request_id": scoped_request_id(request_id, revision, "claim"),
                "expected_revision": revision,
            })
            .to_string(),
        )
    })?;
    let claim_rev = claim_resp["item"]["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.claim omitted revision"))?;

    let payload = &entry["payload"];
    let title = payload["title"].as_str().unwrap_or_default();
    let body = payload["body"].as_str().unwrap_or_default();
    let state_str = payload["state"].as_str().unwrap_or("open");
    let labels = string_vec(&payload["labels"]);
    let fields = string_vec(&payload["fields"]);
    let content = IssueContent {
        title,
        body,
        state: state_str,
        labels: &labels,
    };

    let outcome = match op {
        "update_issue" => transport.update_issue(&meta, issue_number, &fields, content),
        other => GhMutationOutcome::DefinitiveFailure {
            message: format!(
                "tracker {} does not support outbound operation {other}",
                meta.tracker_kind.as_str()
            ),
            retryable: false,
        },
    };

    let mut resp = match outcome {
        GhMutationOutcome::Applied(detail) => state.with_store(|store| {
            query(
                store,
                "outbox.complete",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "complete"),
                    "expected_revision": claim_rev,
                    "issue_number": issue_number,
                    "issue_url": detail.url,
                    "remote": remote_snapshot_json(&detail),
                })
                .to_string(),
            )
        })?,
        GhMutationOutcome::Uncertain { message } => state.with_store(|store| {
            query(
                store,
                "outbox.mark_unknown",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "unknown"),
                    "expected_revision": claim_rev,
                    "reason": message,
                })
                .to_string(),
            )
        })?,
        GhMutationOutcome::DefinitiveFailure { message, retryable } => state.with_store(|store| {
            query(
                store,
                "outbox.fail",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "fail"),
                    "expected_revision": claim_rev,
                    "error": message,
                    "retryable": retryable,
                })
                .to_string(),
            )
        })?,
    };
    state.with_store(|store| {
        if let Some(item) = resp.get_mut("item") {
            enrich_outbox_object(store.connection(), item)?;
        }
        Ok(resp)
    })
}

pub(super) fn deliver_with(
    state: &WorkbenchState,
    raw_input: &str,
    transport: &dyn IssueTransport,
) -> Result<Value, WorkbenchError> {
    let top = parse_object(raw_input, "outbox.deliver")?;
    check_allowed_keys(&top, &["id", "repo_path", "request_id"], "outbox.deliver")?;
    let id = required_string(&top, "id")?;
    if !is_record_id(id) {
        return Err(invalid("invalid outbox id"));
    }
    let repo_path = required_string(&top, "repo_path")?;
    let request_id = required_string(&top, "request_id")?;

    let initial_doc =
        state.with_store(|store| query(store, "outbox.get", &json!({ "id": id }).to_string()))?;
    let entry = &initial_doc["item"];

    if entry["outbound_opt_in"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "outbound_disabled",
            "outbound GitHub writes require repository/link outbound opt-in",
        ));
    }
    if entry["confirmed"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "confirmation_required",
            "outbound GitHub write requires explicit confirmation",
        ));
    }
    let has_digest = entry["payload_digest"]
        .as_str()
        .map(str::trim)
        .is_some_and(|d| !d.is_empty());
    if !has_digest {
        return Err(WorkbenchError::new(
            "invalid_state",
            "outbox entry is missing payload_digest",
        ));
    }

    let current_state = entry["state"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted state"))?;
    match current_state {
        "delivered" => return Ok(initial_doc),
        "conflict" => {
            return Err(WorkbenchError::new(
                "conflict",
                "outbox entry has an unresolved 3-way conflict",
            ))
        }
        "delivering" => {
            return Err(WorkbenchError::new(
                "in_flight",
                "outbox entry is already delivering; restart recovery must run first if a previous process died",
            ))
        }
        "pending" | "outcome_unknown" => {}
        other => {
            return Err(WorkbenchError::new(
                "invalid_state",
                format!("cannot deliver outbox entry in state {other}"),
            ))
        }
    }

    let mut revision = entry["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted revision"))?;
    let attempts = entry["attempts"].as_i64().unwrap_or(0);
    let op = entry["op"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted op"))?;
    let repo_slug = entry["repo_slug"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.get omitted repo_slug"))?;
    let idempotency_key = entry["idempotency_key"].as_str().ok_or_else(|| {
        WorkbenchError::new("protocol_error", "outbox.get omitted idempotency_key")
    })?;
    let issue_number = entry["issue_number"]
        .as_u64()
        .or_else(|| entry["payload"]["issue_number"].as_u64());

    let remote = transport.resolve_remote(repo_path, repo_slug)?;
    let mut current_remote: Option<IssueDetail> = None;

    if current_state == "outcome_unknown" {
        if op == "create_issue" {
            let found = transport.find_issue_by_marker(repo_path, &remote, idempotency_key)?;
            let preflight_req = match found {
                Some(ref detail) => json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, revision, "preflight"),
                    "expected_revision": revision,
                    "matched_remote": true,
                    "issue_number": detail.number,
                    "issue_url": detail.url,
                    "remote": remote_snapshot_json(detail),
                }),
                None => json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, revision, "preflight"),
                    "expected_revision": revision,
                    "matched_remote": false,
                }),
            };
            let preflight_resp = state
                .with_store(|store| query(store, "outbox.preflight", &preflight_req.to_string()))?;
            if preflight_resp["item"]["state"] == "delivered" {
                return Ok(preflight_resp);
            }
            revision = preflight_resp["item"]["revision"].as_i64().ok_or_else(|| {
                WorkbenchError::new("protocol_error", "outbox.preflight omitted revision")
            })?;
        } else {
            let num = issue_number.filter(|n| *n >= 1).ok_or_else(|| {
                WorkbenchError::new(
                    "protocol_error",
                    "update_issue outbox entry omitted issue_number",
                )
            })?;
            let detail = transport.view_issue(repo_path, &remote, num)?;
            let preflight_req = json!({
                "id": id,
                "request_id": scoped_request_id(request_id, revision, "preflight"),
                "expected_revision": revision,
                "issue_number": detail.number,
                "issue_url": detail.url,
                "remote": remote_snapshot_json(&detail),
            });
            let preflight_resp = state
                .with_store(|store| query(store, "outbox.preflight", &preflight_req.to_string()))?;
            let next_state = preflight_resp["item"]["state"].as_str().unwrap_or_default();
            if matches!(next_state, "delivered" | "conflict") {
                return Ok(preflight_resp);
            }
            revision = preflight_resp["item"]["revision"].as_i64().ok_or_else(|| {
                WorkbenchError::new("protocol_error", "outbox.preflight omitted revision")
            })?;
            current_remote = Some(detail);
        }
    } else if op == "update_issue" {
        let num = issue_number.filter(|n| *n >= 1).ok_or_else(|| {
            WorkbenchError::new(
                "protocol_error",
                "update_issue outbox entry omitted issue_number",
            )
        })?;
        let detail = transport.view_issue(repo_path, &remote, num)?;
        let preflight_req = json!({
            "id": id,
            "request_id": scoped_request_id(request_id, revision, "preflight"),
            "expected_revision": revision,
            "issue_number": detail.number,
            "issue_url": detail.url,
            "remote": remote_snapshot_json(&detail),
        });
        let preflight_resp = state
            .with_store(|store| query(store, "outbox.preflight", &preflight_req.to_string()))?;
        if preflight_resp["item"]["state"] == "conflict" {
            return Ok(preflight_resp);
        }
        revision = preflight_resp["item"]["revision"].as_i64().ok_or_else(|| {
            WorkbenchError::new("protocol_error", "outbox.preflight omitted revision")
        })?;
        current_remote = Some(detail);
    } else if op == "create_issue" && attempts > 0 {
        // If a previous attempt failed without leaving outcome_unknown, double-check
        // whether our idempotency marker already landed before creating again.
        if let Some(found) = transport.find_issue_by_marker(repo_path, &remote, idempotency_key)? {
            let claim_resp = state.with_store(|store| {
                query(
                    store,
                    "outbox.claim",
                    &json!({
                        "id": id,
                        "request_id": scoped_request_id(request_id, revision, "claim"),
                        "expected_revision": revision,
                    })
                    .to_string(),
                )
            })?;
            let claim_rev = claim_resp["item"]["revision"].as_i64().ok_or_else(|| {
                WorkbenchError::new("protocol_error", "outbox.claim omitted revision")
            })?;
            return state.with_store(|store| {
                query(
                    store,
                    "outbox.complete",
                    &json!({
                        "id": id,
                        "request_id": scoped_request_id(request_id, claim_rev, "complete"),
                        "expected_revision": claim_rev,
                        "issue_number": found.number,
                        "issue_url": found.url,
                        "remote": remote_snapshot_json(&found),
                    })
                    .to_string(),
                )
            });
        }
    }

    let claim_resp = state.with_store(|store| {
        query(
            store,
            "outbox.claim",
            &json!({
                "id": id,
                "request_id": scoped_request_id(request_id, revision, "claim"),
                "expected_revision": revision,
            })
            .to_string(),
        )
    })?;
    let claim_rev = claim_resp["item"]["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "outbox.claim omitted revision"))?;

    let payload = &entry["payload"];
    let title = payload["title"].as_str().unwrap_or_default();
    let body = payload["body"].as_str().unwrap_or_default();
    let state_str = payload["state"].as_str().unwrap_or("open");
    let labels = string_vec(&payload["labels"]);
    let fields = string_vec(&payload["fields"]);
    let content = IssueContent {
        title,
        body,
        state: state_str,
        labels: &labels,
    };

    let outcome = match op {
        "create_issue" => transport.create_issue(repo_path, &remote, content, idempotency_key),
        "update_issue" => {
            let num = issue_number.filter(|n| *n >= 1).ok_or_else(|| {
                WorkbenchError::new(
                    "protocol_error",
                    "update_issue outbox entry omitted issue_number",
                )
            })?;
            transport.update_issue(
                repo_path,
                &remote,
                num,
                &fields,
                content,
                current_remote.as_ref(),
            )
        }
        other => {
            return Err(WorkbenchError::new(
                "protocol_error",
                format!("unsupported outbox operation {other}"),
            ))
        }
    };

    match outcome {
        GhMutationOutcome::Applied(detail) => state.with_store(|store| {
            query(
                store,
                "outbox.complete",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "complete"),
                    "expected_revision": claim_rev,
                    "issue_number": detail.number,
                    "issue_url": detail.url,
                    "remote": remote_snapshot_json(&detail),
                })
                .to_string(),
            )
        }),
        GhMutationOutcome::Uncertain { message } => state.with_store(|store| {
            query(
                store,
                "outbox.mark_unknown",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "unknown"),
                    "expected_revision": claim_rev,
                    "reason": message,
                })
                .to_string(),
            )
        }),
        GhMutationOutcome::DefinitiveFailure { message, retryable } => state.with_store(|store| {
            query(
                store,
                "outbox.fail",
                &json!({
                    "id": id,
                    "request_id": scoped_request_id(request_id, claim_rev, "fail"),
                    "expected_revision": claim_rev,
                    "error": message,
                    "retryable": retryable,
                })
                .to_string(),
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::super::Inner;
    use super::*;
    use crate::github::outbox_marker;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;

    struct MockTransport {
        slug: String,
        viewed: RefCell<HashMap<u64, IssueDetail>>,
        marker_hits: RefCell<HashMap<String, IssueDetail>>,
        create_outcomes: RefCell<Vec<GhMutationOutcome>>,
        update_outcomes: RefCell<Vec<GhMutationOutcome>>,
        create_calls: RefCell<usize>,
        update_calls: RefCell<usize>,
    }

    impl MockTransport {
        fn new(slug: &str) -> Self {
            Self {
                slug: slug.to_owned(),
                viewed: RefCell::new(HashMap::new()),
                marker_hits: RefCell::new(HashMap::new()),
                create_outcomes: RefCell::new(Vec::new()),
                update_outcomes: RefCell::new(Vec::new()),
                create_calls: RefCell::new(0),
                update_calls: RefCell::new(0),
            }
        }

        fn git_ref(&self) -> GitHubRepoRef {
            let (owner, name) = self.slug.split_once('/').unwrap();
            GitHubRepoRef {
                host: "github.com".into(),
                owner: owner.into(),
                name: name.into(),
            }
        }
    }

    impl IssueTransport for MockTransport {
        fn resolve_remote(
            &self,
            _repo_path: &str,
            expected_slug: &str,
        ) -> Result<GitHubRepoRef, WorkbenchError> {
            assert_eq!(expected_slug, self.slug);
            Ok(self.git_ref())
        }

        fn view_issue(
            &self,
            _repo_path: &str,
            _remote: &GitHubRepoRef,
            number: u64,
        ) -> Result<IssueDetail, WorkbenchError> {
            self.viewed
                .borrow()
                .get(&number)
                .cloned()
                .ok_or_else(|| WorkbenchError::new("not_found", format!("missing #{number}")))
        }

        fn find_issue_by_marker(
            &self,
            _repo_path: &str,
            _remote: &GitHubRepoRef,
            idempotency_key: &str,
        ) -> Result<Option<IssueDetail>, WorkbenchError> {
            Ok(self.marker_hits.borrow().get(idempotency_key).cloned())
        }

        fn create_issue(
            &self,
            _repo_path: &str,
            _remote: &GitHubRepoRef,
            _content: IssueContent<'_>,
            _idempotency_key: &str,
        ) -> GhMutationOutcome {
            *self.create_calls.borrow_mut() += 1;
            self.create_outcomes.borrow_mut().remove(0)
        }

        fn update_issue(
            &self,
            _repo_path: &str,
            _remote: &GitHubRepoRef,
            _number: u64,
            _fields: &[String],
            _content: IssueContent<'_>,
            _current_remote: Option<&IssueDetail>,
        ) -> GhMutationOutcome {
            *self.update_calls.borrow_mut() += 1;
            self.update_outcomes.borrow_mut().remove(0)
        }
    }

    fn host_state(profile_path: &Path) -> WorkbenchState {
        WorkbenchState(Arc::new(Inner {
            path: Some(profile_path.to_path_buf()),
            ..Inner::default()
        }))
    }

    fn seed_task(state: &WorkbenchState, locked: &[&str]) {
        state
            .request(
                "repositories.put",
                &json!({
                    "id": "repo",
                    "request_id": "put-repo",
                    "expected_revision": 0,
                    "name": "repo",
                    "identity_key": "local:/tmp/repo",
                })
                .to_string(),
            )
            .unwrap();
        state
            .request(
                "items.put",
                &json!({
                    "id": "task-1",
                    "request_id": "put-task-1",
                    "expected_revision": 0,
                    "title": "Local title",
                    "description": "Local body",
                    "status": "ready",
                    "labels": ["sync"],
                    "locked_fields": locked,
                    "repository_ids": ["repo"],
                    "primary_repository_id": "repo",
                })
                .to_string(),
            )
            .unwrap();
    }

    #[test]
    fn inbound_poll_surfaces_proposals_honoring_locked_fields_and_dismissal() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        seed_task(&state, &["title"]);

        state
            .request(
                "github_sync.link",
                &json!({
                    "id": "sync-1",
                    "request_id": "link-1",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "repo_slug": "acme/widgets",
                    "issue_number": 42,
                    "issue_url": "https://github.com/acme/widgets/issues/42",
                    "outbound_opt_in": false,
                    "last_seen": {
                        "title": "Local title",
                        "body": "Local body",
                        "state": "open",
                        "labels": ["sync"],
                    }
                })
                .to_string(),
            )
            .unwrap();

        let transport = MockTransport::new("acme/widgets");
        transport.viewed.borrow_mut().insert(
            42,
            IssueDetail {
                number: 42,
                title: "Remote renamed title".into(),
                body: format!("Remote updated body\n\n{}", outbox_marker("prev-key")),
                state: "open".into(),
                url: "https://github.com/acme/widgets/issues/42".into(),
                labels: vec!["sync".into(), "triage".into()],
                updated_at: "2026-11-14T09:00:00Z".into(),
            },
        );

        let polled = poll_with(
            &state,
            &json!({
                "id": "sync-1",
                "repo_path": dir.path(),
                "request_id": "poll-1",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        let proposal = &polled["item"]["pending_proposal"];
        assert_eq!(proposal["locked_skipped"], json!(["title"]));
        assert_eq!(proposal["remote"]["body"], "Remote updated body");

        let rev = polled["item"]["revision"].as_i64().unwrap();
        state
            .request(
                "github_sync.accept",
                &json!({
                    "id": "sync-1",
                    "request_id": "accept-1",
                    "expected_revision": rev,
                })
                .to_string(),
            )
            .unwrap();
        let updated_task = state
            .request("items.get", &json!({ "id": "task-1" }).to_string())
            .unwrap();
        // Locked `title` kept local value; unlocked `body` and `labels` accepted remote.
        assert_eq!(updated_task["item"]["title"], "Local title");
        assert_eq!(updated_task["item"]["description"], "Remote updated body");
        assert_eq!(updated_task["item"]["labels"], json!(["sync", "triage"]));

        // Next remote edit -> dismiss ignores identical remote digest until changed again.
        transport.viewed.borrow_mut().insert(
            42,
            IssueDetail {
                number: 42,
                title: "Remote renamed title".into(),
                body: "Second remote body".into(),
                state: "closed".into(),
                url: "https://github.com/acme/widgets/issues/42".into(),
                labels: vec!["triage".into()],
                updated_at: "2026-11-14T09:05:00Z".into(),
            },
        );
        let sync_rev = state
            .request("github_sync.get", &json!({ "id": "sync-1" }).to_string())
            .unwrap()["item"]["revision"]
            .as_i64()
            .unwrap();
        assert_eq!(sync_rev, 3);
        let second_poll = poll_with(
            &state,
            &json!({
                "task_id": "task-1",
                "repo_path": dir.path(),
                "request_id": "poll-2",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert!(second_poll["item"]["pending_proposal"].is_object());
        let dismissed = state
            .request(
                "github_sync.dismiss",
                &json!({
                    "id": "sync-1",
                    "request_id": "dismiss-1",
                    "expected_revision": second_poll["item"]["revision"],
                })
                .to_string(),
            )
            .unwrap();
        assert!(dismissed["item"]["pending_proposal"].is_null());
        let re_polled = poll_with(
            &state,
            &json!({
                "id": "sync-1",
                "repo_path": dir.path(),
                "request_id": "poll-3",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert!(
            re_polled["item"]["pending_proposal"].is_null(),
            "dismissed digest must suppress re-proposing unchanged remote state"
        );
    }

    #[test]
    fn outbound_create_recovers_after_restart_without_duplicating_issue() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        seed_task(&state, &[]);

        // Outbound enqueue refuses without explicit confirmation; delivery refuses
        // when `outbound_opt_in` is false.
        let unconfirmed = state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-unconfirmed",
                    "request_id": "enq-unconfirmed",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "op": "create_issue",
                    "repo_slug": "acme/widgets",
                    "outbound_opt_in": true,
                    "confirmed": false,
                    "idempotency_key": "task1-create-unconfirmed",
                })
                .to_string(),
            )
            .unwrap_err();
        assert_eq!(unconfirmed.code, "confirmation_required");

        state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-disabled",
                    "request_id": "enq-disabled",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "op": "create_issue",
                    "repo_slug": "acme/widgets",
                    "outbound_opt_in": false,
                    "confirmed": true,
                    "idempotency_key": "task1-create-disabled",
                })
                .to_string(),
            )
            .unwrap();
        let disabled_transport = MockTransport::new("acme/widgets");
        let refused = deliver_with(
            &state,
            &json!({
                "id": "ob-disabled",
                "repo_path": dir.path(),
                "request_id": "del-disabled",
            })
            .to_string(),
            &disabled_transport,
        )
        .unwrap_err();
        assert_eq!(refused.code, "outbound_disabled");

        let preview = state
            .request(
                "outbox.preview",
                &json!({
                    "task_id": "task-1",
                    "op": "create_issue",
                    "repo_slug": "acme/widgets",
                })
                .to_string(),
            )
            .unwrap();
        let digest = preview["preview"]["payload_digest"]
            .as_str()
            .unwrap()
            .to_owned();

        let enqueued = state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-1",
                    "request_id": "enq-1",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "op": "create_issue",
                    "repo_slug": "acme/widgets",
                    "outbound_opt_in": true,
                    "confirmed": true,
                    "confirm_payload_digest": digest,
                    "idempotency_key": "task1-create-1",
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(enqueued["item"]["state"], "pending");

        // Simulate crash mid-flight: store claimed the row (`delivering`) and
        // GitHub actually created issue #77 containing our idempotency marker.
        state
            .with_store(|store| {
                query(
                    store,
                    "outbox.claim",
                    &json!({
                        "id": "ob-1",
                        "request_id": "crash-claim",
                        "expected_revision": 1,
                    })
                    .to_string(),
                )
            })
            .unwrap();
        assert_eq!(sweep_delivering_on_startup(&state), 1);

        let transport = MockTransport::new("acme/widgets");
        transport.marker_hits.borrow_mut().insert(
            "task1-create-1".into(),
            IssueDetail {
                number: 77,
                title: "Local title".into(),
                body: format!("Local body\n\n{}", outbox_marker("task1-create-1")),
                state: "open".into(),
                url: "https://github.com/acme/widgets/issues/77".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-11-14T09:10:00Z".into(),
            },
        );

        let reconciled = deliver_with(
            &state,
            &json!({
                "id": "ob-1",
                "repo_path": dir.path(),
                "request_id": "deliver-recover",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(reconciled["item"]["state"], "delivered");
        assert_eq!(reconciled["item"]["issue_number"], 77);
        assert_eq!(
            *transport.create_calls.borrow(),
            0,
            "marker recovery must link existing issue without creating a duplicate"
        );
    }

    #[test]
    fn outbound_update_halts_on_conflict_and_retries_transient_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        seed_task(&state, &[]);
        state
            .request(
                "github_sync.link",
                &json!({
                    "id": "sync-u",
                    "request_id": "link-u",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "repo_slug": "acme/widgets",
                    "issue_number": 91,
                    "outbound_opt_in": true,
                    "last_seen": {
                        "title": "Original title",
                        "body": "Local body",
                        "state": "open",
                        "labels": ["sync"],
                    }
                })
                .to_string(),
            )
            .unwrap();

        let preview = state
            .request(
                "outbox.preview",
                &json!({
                    "task_id": "task-1",
                    "op": "update_issue",
                    "fields": ["title"],
                })
                .to_string(),
            )
            .unwrap();
        state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-conflict",
                    "request_id": "enq-conflict",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "op": "update_issue",
                    "fields": ["title"],
                    "outbound_opt_in": true,
                    "confirmed": true,
                    "confirm_payload_digest": preview["preview"]["payload_digest"],
                    "idempotency_key": "task1-update-conflict",
                })
                .to_string(),
            )
            .unwrap();

        let transport = MockTransport::new("acme/widgets");
        transport.viewed.borrow_mut().insert(
            91,
            IssueDetail {
                number: 91,
                title: "Edited remotely too".into(),
                body: "Local body".into(),
                state: "open".into(),
                url: "https://github.com/acme/widgets/issues/91".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-11-14T09:12:00Z".into(),
            },
        );
        let halted = deliver_with(
            &state,
            &json!({
                "id": "ob-conflict",
                "repo_path": dir.path(),
                "request_id": "del-conflict",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(halted["item"]["state"], "conflict");
        assert_eq!(halted["item"]["conflict"]["fields"], json!(["title"]));
        assert_eq!(*transport.update_calls.borrow(), 0);

        // Now enqueue a non-conflicting body update (remote matches last_seen body)
        // and verify retryable failure -> retry -> delivered.
        transport.viewed.borrow_mut().insert(
            91,
            IssueDetail {
                number: 91,
                title: "Original title".into(),
                body: "Local body".into(),
                state: "open".into(),
                url: "https://github.com/acme/widgets/issues/91".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-11-14T09:13:00Z".into(),
            },
        );
        state
            .request(
                "items.put",
                &json!({
                    "id": "task-1",
                    "request_id": "edit-task-body",
                    "expected_revision": 1,
                    "title": "Original title",
                    "description": "Updated local body",
                    "status": "ready",
                    "labels": ["sync"],
                    "repository_ids": ["repo"],
                    "primary_repository_id": "repo",
                })
                .to_string(),
            )
            .unwrap();
        // Reset base snapshot to before the edit cleanly.
        state
            .with_store(|store| {
                store
                    .connection()
                    .execute(
                        "UPDATE work_issue_sync SET body=json_set(body,'$.last_seen.body','Local body') WHERE id='sync-u'",
                        [],
                    )
                    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
                Ok(())
            })
            .unwrap();

        let p2 = state
            .request(
                "outbox.preview",
                &json!({
                    "task_id": "task-1",
                    "op": "update_issue",
                    "fields": ["body"],
                })
                .to_string(),
            )
            .unwrap();
        state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-retry",
                    "request_id": "enq-retry",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "op": "update_issue",
                    "fields": ["body"],
                    "outbound_opt_in": true,
                    "confirmed": true,
                    "confirm_payload_digest": p2["preview"]["payload_digest"],
                    "idempotency_key": "task1-update-retry",
                })
                .to_string(),
            )
            .unwrap();

        transport
            .update_outcomes
            .borrow_mut()
            .push(GhMutationOutcome::DefinitiveFailure {
                message: "rate limited".into(),
                retryable: true,
            });
        transport
            .update_outcomes
            .borrow_mut()
            .push(GhMutationOutcome::Applied(IssueDetail {
                number: 91,
                title: "Original title".into(),
                body: "Updated local body".into(),
                state: "open".into(),
                url: "https://github.com/acme/widgets/issues/91".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-11-14T09:15:00Z".into(),
            }));

        let first_try = deliver_with(
            &state,
            &json!({
                "id": "ob-retry",
                "repo_path": dir.path(),
                "request_id": "del-retry-1",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(first_try["item"]["state"], "pending");
        assert_eq!(first_try["item"]["attempts"], 1);
        assert_eq!(first_try["item"]["last_error"], "rate limited");

        // Advance past retry backoff to simulate elapsed delay cleanly.
        state
            .with_store(|store| {
                store
                    .connection()
                    .execute(
                        "UPDATE work_outbox SET body=json_set(body,'$.next_attempt_at',1) WHERE id='ob-retry'",
                        [],
                    )
                    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
                Ok(())
            })
            .unwrap();

        let second_try = deliver_with(
            &state,
            &json!({
                "id": "ob-retry",
                "repo_path": dir.path(),
                "request_id": "del-retry-2",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(second_try["item"]["state"], "delivered");
        assert_eq!(*transport.update_calls.borrow(), 2);
    }

    struct MockTrackerTransport {
        viewed: RefCell<HashMap<String, IssueDetail>>,
        update_outcomes: RefCell<Vec<GhMutationOutcome>>,
        update_calls: RefCell<usize>,
    }

    impl MockTrackerTransport {
        fn new() -> Self {
            Self {
                viewed: RefCell::new(HashMap::new()),
                update_outcomes: RefCell::new(Vec::new()),
                update_calls: RefCell::new(0),
            }
        }
    }

    impl TrackerTransport for MockTrackerTransport {
        fn view_issue(
            &self,
            meta: &TrackerSyncMeta,
            _fallback_number: u64,
        ) -> Result<IssueDetail, WorkbenchError> {
            self.viewed
                .borrow()
                .get(&meta.external_key)
                .cloned()
                .ok_or_else(|| WorkbenchError::new("not_found", "missing tracker issue"))
        }

        fn find_issue_by_marker(
            &self,
            _meta: &TrackerSyncMeta,
            _idempotency_key: &str,
            _fallback_number: u64,
        ) -> Result<Option<IssueDetail>, WorkbenchError> {
            Ok(None)
        }

        fn update_issue(
            &self,
            _meta: &TrackerSyncMeta,
            _fallback_number: u64,
            _fields: &[String],
            _content: IssueContent<'_>,
        ) -> GhMutationOutcome {
            *self.update_calls.borrow_mut() += 1;
            self.update_outcomes.borrow_mut().remove(0)
        }
    }

    #[test]
    fn multi_tracker_linear_and_jira_links_preserve_outbox_seed_poll_and_deliver() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        seed_task(&state, &[]);
        // Seed a second task for Jira
        state
            .request(
                "items.put",
                &json!({
                    "id": "task-2",
                    "request_id": "put-task-2",
                    "expected_revision": 0,
                    "title": "Audit webhook retry backoff",
                    "description": "Initial Jira body",
                    "status": "in_progress",
                    "labels": ["tracker:jira"],
                    "repository_ids": ["repo"],
                    "primary_repository_id": "repo",
                })
                .to_string(),
            )
            .unwrap();

        let linear_link = state
            .request(
                "github_sync.link",
                &json!({
                    "id": "sync-lin-1",
                    "request_id": "link-lin-1",
                    "expected_revision": 0,
                    "task_id": "task-1",
                    "tracker_kind": "linear",
                    "external_key": "ENG-418",
                    "external_id": "lin-uuid-418",
                    "issue_url": "https://linear.app/acme/issue/ENG-418",
                    "outbound_opt_in": false,
                    "outbox_seed": {
                        "op": "update_issue",
                        "state": "pending",
                        "idempotency_key": "tracker:linear:ENG-418:abc",
                        "payload_digest": "a".repeat(64),
                        "confirmed": false,
                    },
                    "last_seen": {
                        "title": "Local title",
                        "body": "Local body",
                        "state": "open",
                        "labels": ["sync"],
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(linear_link["item"]["tracker_kind"], "linear");
        assert_eq!(linear_link["item"]["external_key"], "ENG-418");
        assert_eq!(linear_link["item"]["external_id"], "lin-uuid-418");
        assert_eq!(linear_link["item"]["outbound_opt_in"], false);
        assert_eq!(
            linear_link["item"]["outbox_seed"]["idempotency_key"],
            "tracker:linear:ENG-418:abc"
        );

        let jira_link = state
            .request(
                "github_sync.link",
                &json!({
                    "id": "sync-jira-1",
                    "request_id": "link-jira-1",
                    "expected_revision": 0,
                    "task_id": "task-2",
                    "tracker_kind": "jira",
                    "external_key": "CORE-89",
                    "external_id": "10089",
                    "site_base_url": "https://acme.atlassian.net",
                    "issue_url": "https://acme.atlassian.net/browse/CORE-89",
                    "outbound_opt_in": true,
                    "last_seen": {
                        "title": "Audit webhook retry backoff",
                        "body": "Initial Jira body",
                        "state": "open",
                        "labels": ["tracker:jira"],
                    }
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(jira_link["item"]["tracker_kind"], "jira");
        assert_eq!(jira_link["item"]["external_key"], "CORE-89");

        // Filter by tracker_kind
        let only_linear = state
            .request(
                "github_sync.list",
                &json!({ "tracker_kind": "linear" }).to_string(),
            )
            .unwrap();
        assert_eq!(only_linear["items"].as_array().unwrap().len(), 1);
        assert_eq!(only_linear["items"][0]["external_key"], "ENG-418");

        // Poll Linear via MockTrackerTransport
        let transport = MockTrackerTransport::new();
        transport.viewed.borrow_mut().insert(
            "ENG-418".into(),
            IssueDetail {
                number: 418,
                title: "Persist workspace filter state".into(),
                body: "Local body".into(),
                state: "open".into(),
                url: "https://linear.app/acme/issue/ENG-418".into(),
                labels: vec!["sync".into()],
                updated_at: "2026-12-01T10:00:00Z".into(),
            },
        );
        let polled = poll_tracker_with(
            &state,
            &json!({
                "id": "sync-lin-1",
                "request_id": "poll-lin-1",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(polled["item"]["tracker_kind"], "linear");
        assert!(polled["item"]["pending_proposal"].is_object());

        // Jira outbound preview -> enqueue -> startup sweep -> deliver
        let preview = state
            .request(
                "outbox.preview",
                &json!({
                    "task_id": "task-2",
                    "op": "update_issue",
                    "fields": ["title"],
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(preview["preview"]["tracker_kind"], "jira");
        let digest = preview["preview"]["payload_digest"].as_str().unwrap().to_owned();

        state
            .request(
                "outbox.enqueue",
                &json!({
                    "id": "ob-jira-1",
                    "request_id": "enq-jira-1",
                    "expected_revision": 0,
                    "task_id": "task-2",
                    "op": "update_issue",
                    "fields": ["title"],
                    "outbound_opt_in": true,
                    "confirmed": true,
                    "confirm_payload_digest": digest,
                    "idempotency_key": "tracker-jira-core89-1",
                })
                .to_string(),
            )
            .unwrap();

        // Simulate restart while delivering -> sweep moves Jira entry to outcome_unknown
        state
            .with_store(|store| {
                query(
                    store,
                    "outbox.claim",
                    &json!({
                        "id": "ob-jira-1",
                        "request_id": "claim-jira-crash",
                        "expected_revision": 1,
                    })
                    .to_string(),
                )
            })
            .unwrap();
        assert_eq!(sweep_delivering_on_startup(&state), 1);

        transport.viewed.borrow_mut().insert(
            "CORE-89".into(),
            IssueDetail {
                number: 89,
                title: "Audit webhook retry backoff".into(),
                body: "Initial Jira body".into(),
                state: "open".into(),
                url: "https://acme.atlassian.net/browse/CORE-89".into(),
                labels: vec!["tracker:jira".into()],
                updated_at: "2026-12-01T10:05:00Z".into(),
            },
        );
        transport
            .update_outcomes
            .borrow_mut()
            .push(GhMutationOutcome::Applied(IssueDetail {
                number: 89,
                title: "Audit webhook retry backoff".into(),
                body: "Initial Jira body".into(),
                state: "open".into(),
                url: "https://acme.atlassian.net/browse/CORE-89".into(),
                labels: vec!["tracker:jira".into()],
                updated_at: "2026-12-01T10:06:00Z".into(),
            }));

        let delivered = deliver_tracker_with(
            &state,
            &json!({
                "id": "ob-jira-1",
                "request_id": "deliver-jira-1",
            })
            .to_string(),
            &transport,
        )
        .unwrap();
        assert_eq!(delivered["item"]["state"], "delivered");
        assert_eq!(delivered["item"]["tracker_kind"], "jira");
    }
}
