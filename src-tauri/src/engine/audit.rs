//! Unified provenance and audit timeline across workbench task revisions,
//! board events, landing identities, and verified branch watermarks.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::provenance::{list_green_refs, GreenRefRecord};
use crate::ipc_error::CommandError;
use crate::ledger::ids::parse_event_time;
use crate::ledger::land_identity::{
    list_land_identities_page, LandIdentityQueryOutcome, LandIdentityRecord,
};
use crate::workbench::WorkbenchState;

/// Default page size when the caller omits `limit`.
pub const DEFAULT_AUDIT_LIMIT: usize = 50;
/// Maximum page size allowed per request.
pub const MAX_AUDIT_LIMIT: usize = 200;
/// Maximum per-source fetch batches when client filters narrow rows heavily.
const MAX_FILTER_BATCHES: usize = 4;

/// One branch's verified green-ref watermark and distance to the branch tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchWatermark {
    pub ref_name: String,
    pub branch: String,
    pub verified_oid: String,
    pub tip_oid: Option<String>,
    pub ahead_count: Option<u64>,
    pub at_tip: bool,
    pub updated_at_ms: i64,
}

/// One changed field between consecutive task revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFieldDiff {
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Non-blocking status note surfaced when one audit source cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSourceNotice {
    pub source: String,
    pub message: String,
}

/// Normalized chronological audit entry emitted by `cmd_audit_timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub source: String,
    pub timestamp_ms: i64,
    pub title: String,
    pub summary: String,
    pub actor: Option<String>,
    pub branch: Option<String>,
    pub task_id: Option<String>,
    pub revision: Option<i64>,
    pub event_kind: Option<String>,
    pub payload_summary: Option<String>,
    pub source_oid: Option<String>,
    pub landed_oid: Option<String>,
    pub status: Option<String>,
    pub reverted_by: Option<String>,
    pub is_reverted: bool,
    pub field_diffs: Vec<AuditFieldDiff>,
}

/// Page returned by `cmd_audit_timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditTimelinePage {
    pub entries: Vec<AuditEntry>,
    pub watermarks: Vec<BranchWatermark>,
    pub notices: Vec<AuditSourceNotice>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub total_loaded: u64,
}

/// Query parameters for [`query_audit_timeline`].
#[derive(Debug, Clone, Default)]
pub struct AuditTimelineParams {
    pub sources: Option<Vec<String>>,
    pub branch: Option<String>,
    pub task_id: Option<String>,
    pub query: Option<String>,
    pub reverted_only: bool,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Composite cursor tracking the last consumed boundary of each source.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditCursor {
    pub events: Option<(i64, i64)>,
    pub revisions: Option<(i64, i64)>,
    pub landings: Option<(String, i64)>,
    pub green_ref: Option<(i64, String)>,
}

impl AuditCursor {
    pub fn encode(&self) -> Result<String, CommandError> {
        serde_json::to_string(self)
            .map_err(|e| CommandError::plain(format!("encode audit cursor: {e}")))
    }

    pub fn decode(raw: &str) -> Result<Self, CommandError> {
        serde_json::from_str(raw)
            .map_err(|e| CommandError::plain(format!("invalid audit timeline cursor: {e}")))
    }
}

/// Normalizes Unix seconds into UTC epoch milliseconds.
pub fn normalize_unix_seconds_ms(secs: i64) -> i64 {
    secs.saturating_mul(1000)
}

/// Normalizes an ISO-8601 UTC timestamp string into UTC epoch milliseconds.
pub fn normalize_iso8601_ms(iso: &str) -> i64 {
    parse_event_time(iso)
        .and_then(|ms| i64::try_from(ms).ok())
        .unwrap_or(0)
}

/// Computes a field-by-field diff between two task revision JSON bodies.
pub fn diff_task_revisions(previous: Option<&Value>, current: &Value) -> Vec<AuditFieldDiff> {
    const FIELDS: &[(&str, &str)] = &[
        ("title", "Title"),
        ("status", "Status"),
        ("priority", "Priority"),
        ("severity", "Severity"),
        ("owner", "Owner"),
        ("description", "Description"),
        ("labels", "Labels"),
        ("acceptance_criteria", "Acceptance criteria"),
        ("checklist", "Checklist"),
        ("archived", "Archived"),
        ("due_at", "Due date"),
    ];

    let mut diffs = Vec::new();
    for (key, label) in FIELDS {
        let after_val = current.get(*key).and_then(format_diff_value);
        let before_val = previous
            .and_then(|prev| prev.get(*key))
            .and_then(format_diff_value);
        if previous.is_none() {
            if matches!(*key, "title" | "status" | "priority" | "owner") && after_val.is_some() {
                diffs.push(AuditFieldDiff {
                    field: (*label).to_string(),
                    before: None,
                    after: after_val,
                });
            }
        } else if before_val != after_val {
            diffs.push(AuditFieldDiff {
                field: (*label).to_string(),
                before: before_val,
                after: after_val,
            });
        }
    }
    diffs
}

fn format_diff_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(truncate_preview(trimmed, 240))
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                None
            } else {
                let rendered: Vec<String> = items
                    .iter()
                    .take(8)
                    .map(|item| match item {
                        Value::String(s) => s.clone(),
                        Value::Object(map) => map
                            .get("text")
                            .and_then(Value::as_str)
                            .map(|text| {
                                let done =
                                    map.get("done").and_then(Value::as_bool).unwrap_or(false);
                                format!("{} {}", if done { "[x]" } else { "[ ]" }, text)
                            })
                            .unwrap_or_else(|| item.to_string()),
                        other => other.to_string(),
                    })
                    .collect();
                Some(truncate_preview(&rendered.join(", "), 240))
            }
        }
        Value::Object(_) => Some(truncate_preview(&value.to_string(), 240)),
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

fn strip_refs_heads(target_ref: &str) -> &str {
    target_ref.strip_prefix("refs/heads/").unwrap_or(target_ref)
}

#[derive(Debug, Clone)]
enum SourceCursorKey {
    Event(i64, i64),
    Revision(i64, i64),
    Landing(String, i64),
    GreenRef(i64, String),
}

#[derive(Debug, Clone)]
struct Candidate {
    entry: AuditEntry,
    cursor_key: SourceCursorKey,
}

struct SourceFetchResult {
    candidates: Vec<Candidate>,
    has_more: bool,
}

/// Queries and merges all four audit sources into one normalized, paginated timeline.
pub fn query_audit_timeline(
    repo: &Path,
    workbench: &WorkbenchState,
    params: AuditTimelineParams,
) -> Result<AuditTimelinePage, CommandError> {
    let limit = params
        .limit
        .map(|v| (v as usize).clamp(1, MAX_AUDIT_LIMIT))
        .unwrap_or(DEFAULT_AUDIT_LIMIT);

    let cursor = match params
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => AuditCursor::decode(raw)?,
        None => AuditCursor::default(),
    };

    let enabled_sources: HashSet<&str> = match &params.sources {
        Some(list) if !list.is_empty() => list.iter().map(String::as_str).collect(),
        _ => ["task_edit", "board_event", "landing", "green_ref"]
            .into_iter()
            .collect(),
    };

    let branch_filter = params
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let task_filter = params
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let query_filter = params
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let reverted_only = params.reverted_only;

    let mut notices = Vec::new();
    let mut watermarks = Vec::new();
    let mut green_candidates = Vec::new();
    let mut green_has_more = false;

    // 1. Green refs (always read watermarks for top ribbon; also emit green_ref timeline rows).
    match list_green_refs(repo) {
        Ok(records) => {
            watermarks = records.iter().map(watermark_from_green_ref).collect();
            watermarks.sort_by(|a, b| a.branch.cmp(&b.branch));

            if enabled_sources.contains("green_ref") && !reverted_only {
                let mut all_green: Vec<Candidate> = records
                    .iter()
                    .map(candidate_from_green_ref)
                    .filter(|c| {
                        matches_filters(
                            &c.entry,
                            branch_filter.as_deref(),
                            task_filter.as_deref(),
                            query_filter.as_deref(),
                            reverted_only,
                        )
                    })
                    .collect();
                all_green.sort_by(|a, b| {
                    b.entry
                        .timestamp_ms
                        .cmp(&a.entry.timestamp_ms)
                        .then_with(|| b.entry.id.cmp(&a.entry.id))
                });
                if let Some((before_ts, ref before_id)) = cursor.green_ref {
                    all_green.retain(|c| {
                        c.entry.timestamp_ms < before_ts
                            || (c.entry.timestamp_ms == before_ts
                                && c.entry.id.as_str() < before_id.as_str())
                    });
                }
                if all_green.len() > limit {
                    green_has_more = true;
                    all_green.truncate(limit + 1);
                }
                green_candidates = all_green;
            }
        }
        Err(err) => {
            notices.push(AuditSourceNotice {
                source: "green_refs".to_string(),
                message: format!("Branch green refs could not be read: {}", err.message()),
            });
        }
    }

    // 2. Landing identities from .devcouncil/ledger.sqlite
    let mut landing_fetch = SourceFetchResult {
        candidates: Vec::new(),
        has_more: false,
    };
    if enabled_sources.contains("landing") {
        let mut cursor_pos = cursor.landings.clone();
        let mut collected = Vec::new();
        let mut source_has_more = false;
        let batch_limit = limit + 1;
        for _ in 0..MAX_FILTER_BATCHES {
            let before = cursor_pos.as_ref().map(|(at, id)| (at.as_str(), *id));
            match list_land_identities_page(repo, branch_filter.as_deref(), before, batch_limit) {
                Ok(LandIdentityQueryOutcome::Ready(page)) => {
                    source_has_more = page.has_more;
                    if let Some(last) = page.records.last() {
                        cursor_pos = Some((last.recorded_at.clone(), last.id));
                    }
                    for rec in &page.records {
                        let cand = candidate_from_landing(rec);
                        if matches_filters(
                            &cand.entry,
                            branch_filter.as_deref(),
                            task_filter.as_deref(),
                            query_filter.as_deref(),
                            reverted_only,
                        ) {
                            collected.push(cand);
                        }
                    }
                    if collected.len() >= limit + 1 || !source_has_more || page.records.is_empty() {
                        break;
                    }
                }
                Ok(LandIdentityQueryOutcome::Unavailable(msg)) => {
                    notices.push(AuditSourceNotice {
                        source: "ledger".to_string(),
                        message: msg,
                    });
                    source_has_more = false;
                    break;
                }
                Err(err) => {
                    notices.push(AuditSourceNotice {
                        source: "ledger".to_string(),
                        message: format!("Landing records could not be read: {}", err.message()),
                    });
                    source_has_more = false;
                    break;
                }
            }
        }
        landing_fetch = SourceFetchResult {
            candidates: collected,
            has_more: source_has_more,
        };
    }

    // 3 & 4. Workbench task revisions & board events
    let want_revisions = enabled_sources.contains("task_edit") && !reverted_only;
    let want_events = enabled_sources.contains("board_event") && !reverted_only;
    let mut revision_fetch = SourceFetchResult {
        candidates: Vec::new(),
        has_more: false,
    };
    let mut event_fetch = SourceFetchResult {
        candidates: Vec::new(),
        has_more: false,
    };

    if want_revisions || want_events {
        match workbench.open_readonly_upgraded() {
            Ok(store) => {
                let conn = store.connection();
                if want_revisions {
                    match fetch_task_revisions(
                        conn,
                        cursor.revisions,
                        limit,
                        branch_filter.as_deref(),
                        task_filter.as_deref(),
                        query_filter.as_deref(),
                    ) {
                        Ok(res) => revision_fetch = res,
                        Err(err) => notices.push(AuditSourceNotice {
                            source: "workbench".to_string(),
                            message: format!("Task revisions could not be read: {}", err.message()),
                        }),
                    }
                }
                if want_events {
                    match fetch_board_events(
                        conn,
                        cursor.events,
                        limit,
                        branch_filter.as_deref(),
                        task_filter.as_deref(),
                        query_filter.as_deref(),
                    ) {
                        Ok(res) => event_fetch = res,
                        Err(err) => notices.push(AuditSourceNotice {
                            source: "workbench".to_string(),
                            message: format!("Board events could not be read: {}", err.message()),
                        }),
                    }
                }
            }
            Err(err) => {
                notices.push(AuditSourceNotice {
                    source: "workbench".to_string(),
                    message: format!("Workbench history is unavailable: {}", err.message),
                });
            }
        }
    }

    // Merge all candidates in reverse chronological order, tie-breaking by id DESC.
    let mut all_candidates = Vec::with_capacity(
        green_candidates.len()
            + landing_fetch.candidates.len()
            + revision_fetch.candidates.len()
            + event_fetch.candidates.len(),
    );
    all_candidates.extend(green_candidates);
    all_candidates.extend(landing_fetch.candidates);
    all_candidates.extend(revision_fetch.candidates);
    all_candidates.extend(event_fetch.candidates);

    all_candidates.sort_by(|a, b| {
        b.entry
            .timestamp_ms
            .cmp(&a.entry.timestamp_ms)
            .then_with(|| b.entry.id.cmp(&a.entry.id))
    });

    let overflowed = all_candidates.len() > limit;
    let has_more = overflowed
        || green_has_more
        || landing_fetch.has_more
        || revision_fetch.has_more
        || event_fetch.has_more;

    all_candidates.truncate(limit);

    // Advance per-source cursor boundaries strictly for consumed rows.
    let mut next_cursor_state = cursor;
    for cand in &all_candidates {
        match &cand.cursor_key {
            SourceCursorKey::Event(at, seq) => next_cursor_state.events = Some((*at, *seq)),
            SourceCursorKey::Revision(updated_at, rowid) => {
                next_cursor_state.revisions = Some((*updated_at, *rowid));
            }
            SourceCursorKey::Landing(recorded_at, id) => {
                next_cursor_state.landings = Some((recorded_at.clone(), *id));
            }
            SourceCursorKey::GreenRef(ts_ms, id) => {
                next_cursor_state.green_ref = Some((*ts_ms, id.clone()));
            }
        }
    }

    let entries: Vec<AuditEntry> = all_candidates.into_iter().map(|c| c.entry).collect();
    let total_loaded = entries.len() as u64;
    let next_cursor = if has_more && !entries.is_empty() {
        Some(next_cursor_state.encode()?)
    } else {
        None
    };

    Ok(AuditTimelinePage {
        entries,
        watermarks,
        notices,
        has_more: next_cursor.is_some(),
        next_cursor,
        total_loaded,
    })
}

fn watermark_from_green_ref(rec: &GreenRefRecord) -> BranchWatermark {
    let at_tip =
        rec.ahead_count == Some(0) || (rec.tip_oid.as_deref() == Some(rec.verified_oid.as_str()));
    BranchWatermark {
        ref_name: rec.ref_name.clone(),
        branch: rec.branch.clone(),
        verified_oid: rec.verified_oid.clone(),
        tip_oid: rec.tip_oid.clone(),
        ahead_count: rec.ahead_count,
        at_tip,
        updated_at_ms: normalize_unix_seconds_ms(rec.committer_unix_secs),
    }
}

fn candidate_from_green_ref(rec: &GreenRefRecord) -> Candidate {
    let ts_ms = normalize_unix_seconds_ms(rec.committer_unix_secs);
    let short = short_oid(&rec.verified_oid);
    let id = format!("green:{}:{}", rec.branch, short);
    let tip_note = match rec.ahead_count {
        Some(0) => "at branch tip".to_string(),
        Some(n) => format!("tip +{n} ahead"),
        None => "branch tip unavailable".to_string(),
    };
    let entry = AuditEntry {
        id: id.clone(),
        source: "green_ref".to_string(),
        timestamp_ms: ts_ms,
        title: format!("{} advanced to {}", rec.ref_name, short),
        summary: format!("Verified watermark for {} ({})", rec.branch, tip_note),
        actor: Some("ci-bot".to_string()),
        branch: Some(rec.ref_name.clone()),
        task_id: None,
        revision: None,
        event_kind: None,
        payload_summary: None,
        source_oid: None,
        landed_oid: Some(rec.verified_oid.clone()),
        status: Some("verified".to_string()),
        reverted_by: None,
        is_reverted: false,
        field_diffs: Vec::new(),
    };
    Candidate {
        entry,
        cursor_key: SourceCursorKey::GreenRef(ts_ms, id),
    }
}

fn candidate_from_landing(rec: &LandIdentityRecord) -> Candidate {
    let ts_ms = normalize_iso8601_ms(&rec.recorded_at);
    let branch_short = strip_refs_heads(&rec.target_ref);
    let src_short = short_oid(&rec.source_oid);
    let land_short = short_oid(&rec.landed_oid);
    let is_reverted = rec.reverted_by.is_some();
    let status = if is_reverted {
        "reverted".to_string()
    } else {
        rec.status.clone()
    };
    let title = if let Some(rev_oid) = rec.reverted_by.as_deref() {
        format!(
            "{} reverted by {} on {}",
            land_short,
            short_oid(rev_oid),
            branch_short
        )
    } else {
        format!("Landed {} -> {} on {}", src_short, land_short, branch_short)
    };
    let summary = if let Some(rev_oid) = rec.reverted_by.as_deref() {
        format!(
            "Source {} landed as {} and was reverted by {}",
            src_short,
            land_short,
            short_oid(rev_oid)
        )
    } else {
        format!(
            "Source {} recorded onto {} ({})",
            src_short, rec.target_ref, rec.status
        )
    };
    let entry = AuditEntry {
        id: format!("land:{}", rec.id),
        source: "landing".to_string(),
        timestamp_ms: ts_ms,
        title,
        summary,
        actor: None,
        branch: Some(rec.target_ref.clone()),
        task_id: None,
        revision: None,
        event_kind: None,
        payload_summary: rec.invocation_id.clone(),
        source_oid: Some(rec.source_oid.clone()),
        landed_oid: Some(rec.landed_oid.clone()),
        status: Some(status),
        reverted_by: rec.reverted_by.clone(),
        is_reverted,
        field_diffs: Vec::new(),
    };
    Candidate {
        entry,
        cursor_key: SourceCursorKey::Landing(rec.recorded_at.clone(), rec.id),
    }
}

fn fetch_task_revisions(
    conn: &rusqlite::Connection,
    start_cursor: Option<(i64, i64)>,
    limit: usize,
    branch_filter: Option<&str>,
    task_filter: Option<&str>,
    query_filter: Option<&str>,
) -> Result<SourceFetchResult, CommandError> {
    let mut cursor_pos = start_cursor;
    let mut collected = Vec::new();
    let mut has_more = false;
    let batch_limit = (limit + 1) as i64;
    let mut prev_cache: HashMap<(String, i64), Option<Value>> = HashMap::new();

    for _ in 0..MAX_FILTER_BATCHES {
        let mut rows_out: Vec<(i64, String, i64, String, i64)> = Vec::new();
        if let Some((before_updated, before_rowid)) = cursor_pos {
            let mut stmt = conn
                .prepare(
                    "SELECT rowid, entity_id, revision, body,
                            COALESCE(CAST(json_extract(body, '$.updated_at') AS INTEGER), 0) AS updated_at
                     FROM work_revisions
                     WHERE entity_type = 'item'
                       AND (?1 IS NULL OR entity_id = ?1)
                       AND (COALESCE(CAST(json_extract(body, '$.updated_at') AS INTEGER), 0) < ?2
                            OR (COALESCE(CAST(json_extract(body, '$.updated_at') AS INTEGER), 0) = ?2 AND rowid < ?3))
                     ORDER BY updated_at DESC, rowid DESC
                     LIMIT ?4",
                )
                .map_err(|e| CommandError::plain(format!("work_revisions prepare: {e}")))?;
            let mapped = stmt
                .query_map(
                    params![task_filter, before_updated, before_rowid, batch_limit],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
                .map_err(|e| CommandError::plain(format!("work_revisions query: {e}")))?;
            for r in mapped {
                rows_out
                    .push(r.map_err(|e| CommandError::plain(format!("work_revisions row: {e}")))?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT rowid, entity_id, revision, body,
                            COALESCE(CAST(json_extract(body, '$.updated_at') AS INTEGER), 0) AS updated_at
                     FROM work_revisions
                     WHERE entity_type = 'item'
                       AND (?1 IS NULL OR entity_id = ?1)
                     ORDER BY updated_at DESC, rowid DESC
                     LIMIT ?2",
                )
                .map_err(|e| CommandError::plain(format!("work_revisions prepare: {e}")))?;
            let mapped = stmt
                .query_map(params![task_filter, batch_limit], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| CommandError::plain(format!("work_revisions query: {e}")))?;
            for r in mapped {
                rows_out
                    .push(r.map_err(|e| CommandError::plain(format!("work_revisions row: {e}")))?);
            }
        }

        has_more = rows_out.len() > limit;
        rows_out.truncate(limit);
        if let Some((rowid, _, _, _, updated_at)) = rows_out.last() {
            cursor_pos = Some((*updated_at, *rowid));
        }

        for (rowid, entity_id, revision, body_str, updated_at) in &rows_out {
            let current: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
            let prev = if *revision > 1 {
                let key = (entity_id.clone(), revision - 1);
                prev_cache
                    .entry(key)
                    .or_insert_with(|| load_revision_body(conn, entity_id, revision - 1))
                    .clone()
            } else {
                None
            };
            let field_diffs = diff_task_revisions(prev.as_ref(), &current);
            let task_title = current
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled task");
            let owner = current
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let status = current
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string);
            let changed_summary = if *revision == 1 {
                format!("Created: {task_title}")
            } else if !field_diffs.is_empty() {
                let names: Vec<&str> = field_diffs.iter().map(|d| d.field.as_str()).collect();
                format!("Updated {}", names.join(", "))
            } else {
                format!("Revision {revision} recorded")
            };

            let entry = AuditEntry {
                id: format!("rev:{entity_id}:{revision}"),
                source: "task_edit".to_string(),
                timestamp_ms: normalize_unix_seconds_ms(*updated_at),
                title: format!("Task {entity_id} · Rev {revision} · {changed_summary}"),
                summary: task_title.to_string(),
                actor: owner,
                branch: None,
                task_id: Some(entity_id.clone()),
                revision: Some(*revision),
                event_kind: None,
                payload_summary: None,
                source_oid: None,
                landed_oid: None,
                status,
                reverted_by: None,
                is_reverted: false,
                field_diffs,
            };

            if matches_filters(&entry, branch_filter, task_filter, query_filter, false) {
                collected.push(Candidate {
                    entry,
                    cursor_key: SourceCursorKey::Revision(*updated_at, *rowid),
                });
            }
        }

        if collected.len() >= limit + 1 || !has_more || rows_out.is_empty() {
            break;
        }
    }

    Ok(SourceFetchResult {
        candidates: collected,
        has_more,
    })
}

fn load_revision_body(
    conn: &rusqlite::Connection,
    entity_id: &str,
    revision: i64,
) -> Option<Value> {
    let body: String = conn
        .query_row(
            "SELECT body FROM work_revisions WHERE entity_type = 'item' AND entity_id = ?1 AND revision = ?2",
            params![entity_id, revision],
            |row| row.get(0),
        )
        .ok()?;
    serde_json::from_str(&body).ok()
}

fn fetch_board_events(
    conn: &rusqlite::Connection,
    start_cursor: Option<(i64, i64)>,
    limit: usize,
    branch_filter: Option<&str>,
    task_filter: Option<&str>,
    query_filter: Option<&str>,
) -> Result<SourceFetchResult, CommandError> {
    let mut cursor_pos = start_cursor;
    let mut collected = Vec::new();
    let mut has_more = false;
    let batch_limit = (limit + 1) as i64;

    for _ in 0..MAX_FILTER_BATCHES {
        let mut rows_out: Vec<(i64, String, String, i64, i64, String)> = Vec::new();
        if let Some((before_at, before_seq)) = cursor_pos {
            let mut stmt = conn
                .prepare(
                    "SELECT sequence, kind, entity_id, revision, at, payload
                     FROM work_events
                     WHERE (?1 IS NULL OR entity_id = ?1)
                       AND (at < ?2 OR (at = ?2 AND sequence < ?3))
                     ORDER BY at DESC, sequence DESC
                     LIMIT ?4",
                )
                .map_err(|e| CommandError::plain(format!("work_events prepare: {e}")))?;
            let mapped = stmt
                .query_map(
                    params![task_filter, before_at, before_seq, batch_limit],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                )
                .map_err(|e| CommandError::plain(format!("work_events query: {e}")))?;
            for r in mapped {
                rows_out.push(r.map_err(|e| CommandError::plain(format!("work_events row: {e}")))?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT sequence, kind, entity_id, revision, at, payload
                     FROM work_events
                     WHERE (?1 IS NULL OR entity_id = ?1)
                     ORDER BY at DESC, sequence DESC
                     LIMIT ?2",
                )
                .map_err(|e| CommandError::plain(format!("work_events prepare: {e}")))?;
            let mapped = stmt
                .query_map(params![task_filter, batch_limit], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(|e| CommandError::plain(format!("work_events query: {e}")))?;
            for r in mapped {
                rows_out.push(r.map_err(|e| CommandError::plain(format!("work_events row: {e}")))?);
            }
        }

        has_more = rows_out.len() > limit;
        rows_out.truncate(limit);
        if let Some((seq, _, _, _, at, _)) = rows_out.last() {
            cursor_pos = Some((*at, *seq));
        }

        for (seq, kind, entity_id, revision, at, payload_raw) in &rows_out {
            let payload_pretty = serde_json::from_str::<Value>(payload_raw)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or_else(|| payload_raw.clone());
            let payload_val = serde_json::from_str::<Value>(payload_raw).ok();
            let status_hint = payload_val
                .as_ref()
                .and_then(|v| v.get("status").and_then(Value::as_str))
                .map(str::to_string);
            let title = if let Some(st) = status_hint.as_deref() {
                format!("Task {entity_id} · {kind} ({st})")
            } else {
                format!("Task {entity_id} · {kind}")
            };

            let entry = AuditEntry {
                id: format!("evt:{seq}"),
                source: "board_event".to_string(),
                timestamp_ms: normalize_unix_seconds_ms(*at),
                title,
                summary: format!("Board event #{seq} at revision {revision}"),
                actor: None,
                branch: None,
                task_id: Some(entity_id.clone()),
                revision: Some(*revision),
                event_kind: Some(kind.clone()),
                payload_summary: Some(truncate_preview(&payload_pretty, 2000)),
                source_oid: None,
                landed_oid: None,
                status: status_hint,
                reverted_by: None,
                is_reverted: false,
                field_diffs: Vec::new(),
            };

            if matches_filters(&entry, branch_filter, task_filter, query_filter, false) {
                collected.push(Candidate {
                    entry,
                    cursor_key: SourceCursorKey::Event(*at, *seq),
                });
            }
        }

        if collected.len() >= limit + 1 || !has_more || rows_out.is_empty() {
            break;
        }
    }

    Ok(SourceFetchResult {
        candidates: collected,
        has_more,
    })
}

fn matches_filters(
    entry: &AuditEntry,
    branch_filter: Option<&str>,
    task_filter: Option<&str>,
    query_filter: Option<&str>,
    reverted_only: bool,
) -> bool {
    if reverted_only && !entry.is_reverted {
        return false;
    }
    if let Some(branch) = branch_filter {
        let needle = branch.to_lowercase();
        let entry_branch = entry.branch.as_deref().unwrap_or_default().to_lowercase();
        if !entry_branch.contains(&needle) {
            return false;
        }
    }
    if let Some(task) = task_filter {
        if entry.task_id.as_deref() != Some(task) {
            return false;
        }
    }
    if let Some(q) = query_filter {
        let haystack = [
            entry.title.as_str(),
            entry.summary.as_str(),
            entry.actor.as_deref().unwrap_or_default(),
            entry.branch.as_deref().unwrap_or_default(),
            entry.task_id.as_deref().unwrap_or_default(),
            entry.source_oid.as_deref().unwrap_or_default(),
            entry.landed_oid.as_deref().unwrap_or_default(),
            entry.reverted_by.as_deref().unwrap_or_default(),
            entry.event_kind.as_deref().unwrap_or_default(),
        ]
        .join(" ")
        .to_lowercase();
        if !haystack.contains(q) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_captured;
    use crate::engine::provenance::advance_green_ref;
    use crate::ledger::land_identity::record_land_identity;
    use tempfile::TempDir;

    fn init_repo() -> (TempDir, String) {
        let dir = TempDir::new().expect("tempdir");
        let p = dir.path();
        git_captured(p, &["init", "-b", "main"]).unwrap();
        git_captured(p, &["config", "user.name", "Audit Test"]).unwrap();
        git_captured(p, &["config", "user.email", "audit@example.com"]).unwrap();
        std::fs::write(p.join("README.md"), "hello\n").unwrap();
        git_captured(p, &["add", "README.md"]).unwrap();
        git_captured(p, &["commit", "-m", "initial"]).unwrap();
        let oid = String::from_utf8_lossy(&git_captured(p, &["rev-parse", "HEAD"]).unwrap().stdout)
            .trim()
            .to_string();
        (dir, oid)
    }

    fn seed_workbench(profile: &Path) -> WorkbenchState {
        let wb = WorkbenchState::for_profile(profile);
        let store = wb.open_writable_upgraded().expect("open workbench");
        let conn = store.connection();
        conn.execute(
            "INSERT INTO work_revisions (entity_type, entity_id, revision, body) VALUES ('item', 'task-42', 1, ?1)",
            [r#"{"id":"task-42","revision":1,"updated_at":1700000100,"title":"Auth retry","status":"todo","priority":2,"owner":"alice"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_revisions (entity_type, entity_id, revision, body) VALUES ('item', 'task-42', 2, ?1)",
            [r#"{"id":"task-42","revision":2,"updated_at":1700000200,"title":"Auth retry","status":"review","priority":1,"owner":"alice"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO work_events (kind, entity_id, revision, at, payload) VALUES ('item.updated', 'task-42', 2, 1700000250, ?1)",
            [r#"{"status":"review","priority":1}"#],
        )
        .unwrap();
        wb
    }

    #[test]
    fn normalizes_unix_seconds_and_iso8601_timestamps() {
        assert_eq!(normalize_unix_seconds_ms(1_700_000_100), 1_700_000_100_000);
        assert_eq!(
            normalize_iso8601_ms("2026-04-01T12:00:00.250Z"),
            1_775_044_800_250
        );
        assert_eq!(normalize_iso8601_ms("not-a-timestamp"), 0);
    }

    #[test]
    fn computes_task_revision_field_diffs() {
        let prev = serde_json::json!({
            "title": "Old title",
            "status": "todo",
            "priority": 2,
            "owner": "alice"
        });
        let curr = serde_json::json!({
            "title": "New title",
            "status": "review",
            "priority": 2,
            "owner": "bob"
        });
        let diffs = diff_task_revisions(Some(&prev), &curr);
        assert_eq!(diffs.len(), 3);
        assert_eq!(diffs[0].field, "Title");
        assert_eq!(diffs[0].before.as_deref(), Some("Old title"));
        assert_eq!(diffs[0].after.as_deref(), Some("New title"));
        assert_eq!(diffs[1].field, "Status");
        assert_eq!(diffs[2].field, "Owner");
    }

    #[test]
    fn partial_source_fallback_renders_workbench_and_green_refs_without_ledger() {
        let (repo_dir, head_oid) = init_repo();
        let profile_dir = TempDir::new().unwrap();
        let wb = seed_workbench(&profile_dir.path().join("workbench.sqlite"));
        advance_green_ref(repo_dir.path(), "main", &head_oid).unwrap();

        let page = query_audit_timeline(repo_dir.path(), &wb, AuditTimelineParams::default())
            .expect("query succeeds without ledger");

        assert_eq!(page.watermarks.len(), 1);
        assert_eq!(page.watermarks[0].branch, "main");
        assert!(page.watermarks[0].at_tip);
        assert!(page.notices.iter().any(|n| n.source == "ledger"));
        assert!(page.entries.iter().any(|e| e.source == "task_edit"));
        assert!(page.entries.iter().any(|e| e.source == "board_event"));
        assert!(page.entries.iter().any(|e| e.source == "green_ref"));
        let rev2 = page
            .entries
            .iter()
            .find(|e| e.id == "rev:task-42:2")
            .expect("rev 2 present");
        assert!(rev2.field_diffs.iter().any(|d| d.field == "Status"));
    }

    #[test]
    fn composite_cursor_pagination_has_no_duplicates_and_preserves_order() {
        let (repo_dir, head_oid) = init_repo();
        let profile_dir = TempDir::new().unwrap();
        let wb = seed_workbench(&profile_dir.path().join("workbench.sqlite"));
        advance_green_ref(repo_dir.path(), "main", &head_oid).unwrap();
        record_land_identity(repo_dir.path(), "main", &head_oid, &head_oid).unwrap();

        let mut seen = HashSet::new();
        let mut all_ids = Vec::new();
        let mut prev_ts = i64::MAX;
        let mut cursor = None;

        for _ in 0..10 {
            let page = query_audit_timeline(
                repo_dir.path(),
                &wb,
                AuditTimelineParams {
                    limit: Some(2),
                    cursor: cursor.clone(),
                    ..Default::default()
                },
            )
            .expect("paginated query");

            for entry in &page.entries {
                assert!(
                    seen.insert(entry.id.clone()),
                    "duplicate entry across pages: {}",
                    entry.id
                );
                assert!(
                    entry.timestamp_ms <= prev_ts,
                    "entries out of reverse chronological order"
                );
                prev_ts = entry.timestamp_ms;
                all_ids.push(entry.id.clone());
            }

            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            assert!(cursor.is_some());
        }

        // Expect 2 revisions + 1 board event + 1 landing + 1 green ref = 5 entries
        assert_eq!(all_ids.len(), 5);
    }
}
