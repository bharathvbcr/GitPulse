//! Native next-task suggestion over the in-process `dc_store::Store`.
//!
//! Ranks open board tasks deterministically using a fixed point table over
//! fields the store already holds — no LLM call, no sidecar round-trip, and
//! zero N+1 `items.get` or `evidence.list` queries. Links, descriptions, and
//! verification records are hydrated in batched SQL queries over `json_each(?1)`.
//! Pure read-only: never mutates board state.

use super::{query, verification_gate, WorkbenchError};
use dc_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: u64 = 20;
const PAGE_SIZE: usize = 200;
const MAX_PAGES: usize = 10;
const MAX_VERIFY_PROBES: usize = 12;
const MAX_BLOCKERS: usize = 5;
const MAX_BLOCKED_SHOWN: usize = 20;

pub(crate) const OPEN_STATUSES: [&str; 4] = ["backlog", "ready", "in_progress", "review"];

const PRIORITY_POINTS: [i32; 4] = [100, 60, 25, 0];
const PRIORITY_NAMES: [&str; 4] = ["urgent", "high", "normal", "low"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuggestInput {
    request_id: Option<String>,
    limit: Option<u64>,
    max_priority: Option<u64>,
    repository_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SuggestSignal {
    pub(crate) name: String,
    pub(crate) points: i32,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Suggestion {
    pub(crate) rank: usize,
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) priority: i32,
    pub(crate) score: i32,
    pub(crate) reason: String,
    pub(crate) signals: Vec<SuggestSignal>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SuggestBlocked {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) blocked_by: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct SuggestCounts {
    pub(crate) in_progress: usize,
    pub(crate) review: usize,
    pub(crate) duplicate: usize,
    pub(crate) blocked: usize,
    pub(crate) unread: usize,
    pub(crate) filtered: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct SuggestBoard {
    pub(crate) scanned: usize,
    pub(crate) complete: bool,
    pub(crate) unhydrated: usize,
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct SuggestVerification {
    pub(crate) checked: usize,
    pub(crate) unchecked: usize,
    pub(crate) failed: usize,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SuggestResult {
    pub(crate) ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) request_id: String,
    pub(crate) generated_at: i64,
    pub(crate) suggestions: Vec<Suggestion>,
    pub(crate) blocked: Vec<SuggestBlocked>,
    pub(crate) excluded: SuggestCounts,
    pub(crate) board: SuggestBoard,
    pub(crate) verification: SuggestVerification,
    pub(crate) candidates: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct BoardLink {
    pub(crate) kind: String,
    pub(crate) item_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct BoardItem {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) status: String,
    pub(crate) priority: Option<i32>,
    pub(crate) severity: Option<String>,
    #[serde(default)]
    pub(crate) labels: Vec<String>,
    pub(crate) due_at: Option<i64>,
    #[serde(default)]
    pub(crate) updated_at: i64,
    #[serde(default)]
    pub(crate) archived: bool,
    pub(crate) completed_at: Option<i64>,
    #[serde(default)]
    pub(crate) repository_ids: Vec<String>,
    #[serde(default)]
    pub(crate) primary_repository_id: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) revision: i64,
    #[serde(skip)]
    pub(crate) links: Option<Vec<BoardLink>>,
}

impl BoardItem {
    pub(crate) fn priority_val(&self) -> i32 {
        match self.priority {
            Some(p) if (0..=3).contains(&p) => p,
            _ => 2,
        }
    }

    pub(crate) fn in_repository(&self, id: &str) -> bool {
        self.primary_repository_id == id || self.repository_ids.iter().any(|r| r == id)
    }
}

fn invalid(message: &str) -> WorkbenchError {
    WorkbenchError::new("invalid_input", message)
}

fn short_text(value: &str) -> bool {
    value.len() <= 128
}

/// Validates and normalizes `tasks.suggest` request parameters.
pub(crate) fn params(input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 4096 || !input.trim_start().starts_with('{') {
        return Err(invalid(
            "A suggestion request is a JSON object under 4 KiB.",
        ));
    }
    let parsed: SuggestInput = serde_json::from_str(input).map_err(|e| invalid(&e.to_string()))?;
    let mut out = Map::new();
    if let Some(id) = parsed.request_id {
        if !short_text(&id) {
            return Err(invalid("request_id is at most 128 bytes."));
        }
        out.insert("request_id".into(), json!(id));
    }
    if let Some(id) = parsed.repository_id {
        if !short_text(&id) {
            return Err(invalid("repository_id is at most 128 bytes."));
        }
        out.insert("repository_id".into(), json!(id));
    }
    if let Some(limit) = parsed.limit {
        if limit > MAX_LIMIT {
            return Err(invalid("limit is 1 to 20 (0 means the default)."));
        }
        out.insert("limit".into(), json!(limit));
    }
    if let Some(priority) = parsed.max_priority {
        if priority > 3 {
            return Err(invalid("max_priority is 0 (urgent) to 3 (low)."));
        }
        out.insert("max_priority".into(), json!(priority));
    }
    Ok(Value::Object(out))
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

pub(crate) fn plural(n: i64, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// Runs native next-task suggestion against `store` at the current wall clock.
pub(crate) fn run(store: &Store, input: &str) -> Result<Value, WorkbenchError> {
    let result = run_at(store, input, now_unix())?;
    serde_json::to_value(result)
        .map_err(|e| WorkbenchError::new("store_error", format!("encode suggest result: {e}")))
}

pub(crate) fn run_at(
    store: &Store,
    input: &str,
    now: i64,
) -> Result<SuggestResult, WorkbenchError> {
    let validated = params(input)?;
    let parsed: SuggestInput =
        serde_json::from_value(validated).map_err(|e| invalid(&e.to_string()))?;

    let limit = match parsed.limit {
        Some(0) | None => DEFAULT_LIMIT,
        Some(n) => n as usize,
    };
    let request_id = parsed.request_id.unwrap_or_default();
    let repo_id = parsed.repository_id.unwrap_or_default();
    let max_priority = parsed.max_priority.map(|p| p as i32);

    let (mut items, complete) = read_open_board(store)?;
    batch_hydrate_links_and_descriptions(store, &mut items)?;

    let mut result = SuggestResult {
        ok: true,
        request_id,
        generated_at: now,
        suggestions: Vec::new(),
        blocked: Vec::new(),
        excluded: SuggestCounts::default(),
        board: SuggestBoard {
            scanned: items.len(),
            complete,
            unhydrated: 0,
        },
        verification: SuggestVerification::default(),
        candidates: 0,
    };

    for item in &items {
        if item.links.is_none() {
            result.board.unhydrated += 1;
        }
    }
    if result.board.unhydrated > 0 {
        result.board.complete = false;
    }

    let by_id: HashMap<&str, &BoardItem> = items.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut blocked_by: HashMap<&str, Vec<String>> = HashMap::new();
    let mut unblocks: HashMap<&str, i64> = HashMap::new();
    for item in &items {
        if let Some(links) = &item.links {
            for link in links {
                if link.kind != "blocks" || link.item_id == item.id {
                    continue;
                }
                blocked_by
                    .entry(link.item_id.as_str())
                    .or_default()
                    .push(item.id.clone());
                if by_id.contains_key(link.item_id.as_str()) {
                    *unblocks.entry(item.id.as_str()).or_insert(0) += 1;
                }
            }
        }
    }

    struct Candidate<'a> {
        item: &'a BoardItem,
        signals: Vec<SuggestSignal>,
        score: i32,
    }

    let in_scope = |item: &BoardItem| repo_id.is_empty() || item.in_repository(&repo_id);
    let passes_priority =
        |item: &BoardItem| max_priority.is_none_or(|mp| item.priority_val() <= mp);

    let mut ranked: Vec<Candidate<'_>> = Vec::new();
    for item in &items {
        if !in_scope(item) {
            continue;
        }
        match item.status.as_str() {
            "in_progress" => {
                result.excluded.in_progress += 1;
                continue;
            }
            "review" => {
                result.excluded.review += 1;
                continue;
            }
            "backlog" | "ready" => {}
            _ => continue,
        }
        if item.links.is_none() {
            result.excluded.unread += 1;
            continue;
        }
        if duplicate_loses(item, &by_id) {
            result.excluded.duplicate += 1;
            continue;
        }
        if let Some(mut blockers) = blocked_by.get(item.id.as_str()).cloned() {
            blockers.sort();
            blockers.dedup();
            if !blockers.is_empty() {
                result.excluded.blocked += 1;
                if result.blocked.len() < MAX_BLOCKED_SHOWN {
                    blockers.truncate(MAX_BLOCKERS);
                    result.blocked.push(SuggestBlocked {
                        id: item.id.clone(),
                        title: truncate_chars(&item.title, 300),
                        blocked_by: blockers,
                    });
                }
                continue;
            }
        }
        if !passes_priority(item) {
            result.excluded.filtered += 1;
            continue;
        }
        let signals = score_signals(
            item,
            unblocks.get(item.id.as_str()).copied().unwrap_or(0),
            now,
        );
        let score: i32 = signals.iter().map(|s| s.points).sum();
        ranked.push(Candidate {
            item,
            signals,
            score,
        });
    }
    result.candidates = ranked.len();

    let cmp_candidate = |a: &Candidate<'_>, b: &Candidate<'_>| -> Ordering {
        b.score
            .cmp(&a.score)
            .then_with(|| a.item.priority_val().cmp(&b.item.priority_val()))
            .then_with(|| compare_due(a.item.due_at, b.item.due_at))
            .then_with(|| a.item.id.cmp(&b.item.id))
    };
    ranked.sort_by(cmp_candidate);

    // Probe verification records for top MAX_VERIFY_PROBES candidates in ONE batched SQL query.
    let probe_count = ranked.len().min(MAX_VERIFY_PROBES);
    let probe_ids: Vec<String> = ranked[..probe_count]
        .iter()
        .map(|c| c.item.id.clone())
        .collect();
    let verifications = batch_verification_signals(store, &probe_ids)?;

    for (i, c) in ranked.iter_mut().enumerate() {
        if i >= MAX_VERIFY_PROBES {
            result.verification.unchecked += 1;
            continue;
        }
        result.verification.checked += 1;
        if let Some(signal) = verifications.get(&c.item.id) {
            c.score += signal.points;
            if signal.name == "verification_failed" {
                result.verification.failed += 1;
            }
            c.signals.push(signal.clone());
        }
    }
    ranked.sort_by(cmp_candidate);

    for (i, c) in ranked.into_iter().take(limit).enumerate() {
        let reason = suggest_reason(&c.signals);
        result.suggestions.push(Suggestion {
            rank: i + 1,
            id: c.item.id.clone(),
            title: truncate_chars(&c.item.title, 300),
            status: c.item.status.clone(),
            priority: c.item.priority_val(),
            score: c.score,
            reason,
            signals: c.signals,
        });
    }

    Ok(result)
}

/// Reads all open columns (`backlog`, `ready`, `in_progress`, `review`) via `items.list`.
pub(crate) fn read_open_board(store: &Store) -> Result<(Vec<BoardItem>, bool), WorkbenchError> {
    let mut items = Vec::new();
    let mut complete = true;
    let mut seen = HashSet::new();

    for status in OPEN_STATUSES {
        let mut cursor = String::new();
        for page in 0.. {
            if page == MAX_PAGES {
                complete = false;
                break;
            }
            let mut input = json!({
                "status": status,
                "archived": false,
                "limit": PAGE_SIZE,
            });
            if !cursor.is_empty() {
                input["cursor"] = json!(cursor);
            }
            let out = query(store, "items.list", &input.to_string())?;
            let page_items: Vec<BoardItem> =
                serde_json::from_value(out.get("items").cloned().unwrap_or_else(|| json!([])))
                    .map_err(|e| {
                        WorkbenchError::new("store_error", format!("decode items.list: {e}"))
                    })?;
            let has_more = out
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let next_cursor = out
                .get("next_cursor")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();

            for mut item in page_items {
                if item.id.is_empty()
                    || seen.contains(&item.id)
                    || item.archived
                    || item.completed_at.is_some()
                {
                    continue;
                }
                seen.insert(item.id.clone());
                item.status = status.to_owned();
                items.push(item);
            }
            if !has_more {
                break;
            }
            if next_cursor.is_empty() || next_cursor == cursor {
                complete = false;
                break;
            }
            cursor = next_cursor;
        }
    }
    Ok((items, complete))
}

/// Hydrates `blocks` and `duplicate_of` links and descriptions for all open items
/// in two batched SQL queries (zero N+1 `items.get` calls).
pub(crate) fn batch_hydrate_links_and_descriptions(
    store: &Store,
    items: &mut [BoardItem],
) -> Result<(), WorkbenchError> {
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let ids_json = serde_json::to_string(&ids)
        .map_err(|e| WorkbenchError::new("store_error", format!("encode ids: {e}")))?;
    let unreadable = |e: rusqlite::Error| {
        WorkbenchError::new(
            "store_error",
            format!("batched board hydration failed: {e}"),
        )
    };

    // 1. Single batched query over work_item_links.
    let mut links_by_item: HashMap<String, Vec<BoardLink>> = HashMap::new();
    {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT item_id, kind, target_id
                   FROM work_item_links
                  WHERE item_id IN (SELECT value FROM json_each(?1))
                    AND kind IN ('blocks', 'duplicate_of')",
            )
            .map_err(unreadable)?;
        let rows = stmt
            .query_map([&ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(unreadable)?;
        for row in rows {
            let (item_id, kind, target_id) = row.map_err(unreadable)?;
            links_by_item.entry(item_id).or_default().push(BoardLink {
                kind,
                item_id: target_id,
            });
        }
    }

    // 2. Single batched query over work_items for descriptions and revisions.
    let mut meta_by_item: HashMap<String, (String, i64)> = HashMap::new();
    {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT id, COALESCE(description, ''), revision
                   FROM work_items
                  WHERE deleted = 0 AND id IN (SELECT value FROM json_each(?1))",
            )
            .map_err(unreadable)?;
        let rows = stmt
            .query_map([&ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(unreadable)?;
        for row in rows {
            let (id, desc, rev) = row.map_err(unreadable)?;
            meta_by_item.insert(id, (desc, rev));
        }
    }

    for item in items.iter_mut() {
        let links = links_by_item.remove(&item.id).unwrap_or_default();
        item.links = Some(links);
        if let Some((desc, rev)) = meta_by_item.remove(&item.id) {
            if item.description.is_empty() {
                item.description = desc;
            }
            if rev > 0 {
                item.revision = rev;
            }
        }
    }
    Ok(())
}

/// Fetches the newest `work.verify.task` evidence row per task in ONE batched SQL query.
fn batch_verification_signals(
    store: &Store,
    ids: &[String],
) -> Result<HashMap<String, SuggestSignal>, WorkbenchError> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let ids_json = serde_json::to_string(ids)
        .map_err(|e| WorkbenchError::new("store_error", format!("encode verify ids: {e}")))?;
    let unreadable = |e: rusqlite::Error| {
        WorkbenchError::new(
            "store_error",
            format!("batched verification read failed: {e}"),
        )
    };
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT task_id, data_json
               FROM evidence
              WHERE type = ?1
                AND task_id IN (SELECT value FROM json_each(?2))
              ORDER BY id DESC",
        )
        .map_err(unreadable)?;
    let rows = stmt
        .query_map(
            rusqlite::params![verification_gate::EVIDENCE_TYPE, ids_json],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(unreadable)?;

    let mut settled: HashSet<String> = HashSet::new();
    for row in rows {
        let (task_id, data_json) = row.map_err(unreadable)?;
        if settled.contains(&task_id) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&data_json) else {
            continue;
        };
        let req_id = v.get("request_id").and_then(Value::as_str).unwrap_or("");
        if req_id.is_empty() {
            continue;
        }
        settled.insert(task_id.clone());
        let state = v.get("state").and_then(Value::as_str).unwrap_or("");
        if state == "running" {
            continue;
        }
        let outcome = v.get("outcome").and_then(Value::as_str).unwrap_or("");
        match outcome {
            "passed" => {
                out.insert(
                    task_id,
                    SuggestSignal {
                        name: "verification_passed".into(),
                        points: -25,
                        detail: "its last verification passed".into(),
                    },
                );
            }
            "failed" | "degraded" => {
                out.insert(
                    task_id,
                    SuggestSignal {
                        name: "verification_failed".into(),
                        points: 15,
                        detail: "its last verification found problems".into(),
                    },
                );
            }
            _ => {}
        }
    }
    Ok(out)
}

pub(crate) fn duplicate_loses(item: &BoardItem, by_id: &HashMap<&str, &BoardItem>) -> bool {
    let reach = duplicate_reach(&item.id, by_id);
    for target in reach {
        if target == item.id {
            continue;
        }
        if !duplicate_reach(&target, by_id).contains(&item.id) {
            return true;
        }
        if target < item.id {
            return true;
        }
    }
    false
}

fn duplicate_reach(id: &str, by_id: &HashMap<&str, &BoardItem>) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut stack = vec![id.to_owned()];
    while let Some(cur) = stack.pop() {
        let Some(node) = by_id.get(cur.as_str()) else {
            continue;
        };
        let Some(links) = &node.links else {
            continue;
        };
        for link in links {
            if link.kind != "duplicate_of" {
                continue;
            }
            if !by_id.contains_key(link.item_id.as_str()) {
                continue;
            }
            if seen.insert(link.item_id.clone()) {
                stack.push(link.item_id.clone());
            }
        }
    }
    seen
}

fn compare_due(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

fn severity_points(sev: &str) -> i32 {
    match sev {
        "critical" => 40,
        "high" => 25,
        "medium" => 10,
        _ => 0,
    }
}

fn has_scan_fingerprint(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 21 <= bytes.len() {
        if &bytes[i..i + 5] == b"scan:" {
            let hex_len = bytes[i + 5..]
                .iter()
                .take_while(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                .count();
            if hex_len >= 16 {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn from_scan(item: &BoardItem) -> bool {
    if has_scan_fingerprint(&item.description) {
        return true;
    }
    item.labels.iter().any(|l| has_scan_fingerprint(l))
}

fn score_signals(item: &BoardItem, unblocks: i64, now: i64) -> Vec<SuggestSignal> {
    let mut out = Vec::new();
    let mut add = |name: &str, points: i32, detail: String| {
        if points != 0 {
            out.push(SuggestSignal {
                name: name.to_owned(),
                points,
                detail,
            });
        }
    };
    let p = item.priority_val() as usize;
    add(
        "priority",
        PRIORITY_POINTS[p],
        format!("{} priority", PRIORITY_NAMES[p]),
    );

    if let Some(sev_raw) = &item.severity {
        let sev = sev_raw.trim().to_ascii_lowercase();
        let pts = severity_points(&sev);
        add("severity", pts, format!("{sev} severity"));
    }

    if let Some(due) = item.due_at.filter(|&d| d > 0) {
        let left = due - now;
        if left < 0 {
            let days = (-left) / 86400;
            let detail = if days > 0 {
                format!("overdue by {}", plural(days, "day"))
            } else {
                "overdue".to_owned()
            };
            add("due", 50 + (days.min(14) as i32), detail);
        } else if left <= 2 * 86400 {
            add("due", 35, "due within 2 days".to_owned());
        } else if left <= 7 * 86400 {
            add("due", 20, "due within a week".to_owned());
        }
    }

    if item.updated_at > 0 && now > item.updated_at {
        let days = (now - item.updated_at) / 86400;
        let pts = (days.min(90) / 9) as i32;
        add("age", pts, format!("untouched for {}", plural(days, "day")));
    }

    if unblocks > 0 {
        add(
            "unblocks",
            (unblocks.min(3) * 12) as i32,
            format!("blocks {}", plural(unblocks, "open task")),
        );
    }

    if item.status == "ready" {
        add("ready", 10, "already marked ready".to_owned());
    }

    if from_scan(item) {
        add(
            "scan_finding",
            8,
            "raised by a repository gap scan".to_owned(),
        );
    }

    out
}

fn suggest_reason(signals: &[SuggestSignal]) -> String {
    let mut sorted = signals.to_vec();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.points));
    let parts: Vec<&str> = sorted
        .iter()
        .filter(|s| s.points > 0)
        .take(3)
        .map(|s| s.detail.as_str())
        .collect();
    if parts.is_empty() {
        "no urgency signal; ranked by tie-break".to_owned()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("workbench.sqlite")).unwrap();
        query(
            &store,
            "repositories.put",
            r#"{"id":"r","request_id":"repo-r","expected_revision":0,"name":"r","identity_key":"local:r"}"#,
        )
        .unwrap();
        (dir, store)
    }

    fn put_item(store: &Store, mut body: Value) {
        if let Some(obj) = body.as_object_mut() {
            obj.entry("primary_repository_id")
                .or_insert_with(|| json!("r"));
            obj.entry("repository_ids").or_insert_with(|| json!(["r"]));
        }
        query(store, "items.put", &body.to_string()).unwrap();
    }

    #[test]
    fn forwards_only_what_was_asked_and_nothing_else() {
        assert_eq!(params("{}").unwrap(), json!({}));
        assert_eq!(
            params(r#"{"limit":3,"max_priority":1,"repository_id":"r1","request_id":"q"}"#)
                .unwrap(),
            json!({"limit":3,"max_priority":1,"repository_id":"r1","request_id":"q"})
        );
    }

    #[test]
    fn accepts_what_the_ranking_accepts() {
        assert_eq!(
            params(r#"{"limit":0,"request_id":"","repository_id":""}"#).unwrap(),
            json!({"limit":0,"request_id":"","repository_id":""})
        );
        assert_eq!(params(r#"{"limit":20}"#).unwrap(), json!({"limit":20}));
        let edge = format!(r#"{{"request_id":"{}"}}"#, "x".repeat(128));
        assert!(params(&edge).is_ok());
    }

    #[test]
    fn refuses_what_the_ranking_would_refuse() {
        for bad in [
            r#"{"limit":21}"#,
            r#"{"limit":-1}"#,
            r#"{"max_priority":4}"#,
            r#"{"repository_id":"x"}x"#,
            r#"{"unknown":1}"#,
            "[]",
            "",
        ] {
            assert_eq!(params(bad).unwrap_err().code, "invalid_input", "{bad}");
        }
        let long = format!(r#"{{"request_id":"{}"}}"#, "x".repeat(129));
        assert_eq!(params(&long).unwrap_err().code, "invalid_input");
        let huge = format!(r#"{{"repository_id":"{}"}}"#, "x".repeat(5000));
        assert_eq!(params(&huge).unwrap_err().code, "invalid_input");
    }

    #[test]
    fn native_suggest_ranks_by_signals_respects_blockers_and_duplicates_without_mutating() {
        let (_d, store) = open_store();
        let now = 1_750_000_000_i64;
        put_item(
            &store,
            json!({"id":"blocked","request_id":"r2","expected_revision":0,"title":"Blocked urgent","status":"ready","priority":0}),
        );
        put_item(
            &store,
            json!({"id":"blocker","request_id":"r1","expected_revision":0,"title":"Unblock auth","status":"ready","priority":1,"links":[{"kind":"blocks","item_id":"blocked"}]}),
        );
        put_item(
            &store,
            json!({"id":"dup-a","request_id":"r3","expected_revision":0,"title":"Canonical","status":"backlog","priority":2}),
        );
        put_item(
            &store,
            json!({"id":"dup-b","request_id":"r4","expected_revision":0,"title":"Cycle mate","status":"backlog","priority":2,"links":[{"kind":"duplicate_of","item_id":"dup-a"}]}),
        );
        put_item(
            &store,
            json!({"id":"dup-a","request_id":"r5","expected_revision":1,"title":"Canonical","status":"backlog","priority":2,"links":[{"kind":"duplicate_of","item_id":"dup-b"}]}),
        );

        let rev_before: i64 = store
            .connection()
            .query_row("SELECT SUM(revision) FROM work_items", [], |r| r.get(0))
            .unwrap();

        let res = run_at(&store, r#"{"request_id":"req-1"}"#, now).unwrap();
        assert!(res.ok);
        assert_eq!(res.request_id, "req-1");
        assert!(res.board.complete);
        assert_eq!(res.board.unhydrated, 0);
        assert_eq!(res.excluded.blocked, 1);
        assert_eq!(res.excluded.duplicate, 1);
        assert_eq!(res.blocked.len(), 1);
        assert_eq!(res.blocked[0].id, "blocked");
        assert_eq!(res.blocked[0].blocked_by, vec!["blocker"]);
        // Top suggestion is blocker (high priority + ready + unblocks 1), followed by dup-a (lowest id in cycle).
        assert_eq!(res.suggestions.len(), 2);
        assert_eq!(res.suggestions[0].id, "blocker");
        assert_eq!(res.suggestions[1].id, "dup-a");

        // Pure read-only: revisions unchanged.
        let rev_after: i64 = store
            .connection()
            .query_row("SELECT SUM(revision) FROM work_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rev_before, rev_after);
    }

    #[test]
    fn native_suggest_incorporates_batched_verification_evidence() {
        let (_d, store) = open_store();
        let now = 1_750_000_000_i64;
        put_item(
            &store,
            json!({"id":"passed-task","request_id":"p1","expected_revision":0,"title":"Already verified","status":"backlog","priority":1}),
        );
        put_item(
            &store,
            json!({"id":"failed-task","request_id":"p2","expected_revision":0,"title":"Failed verification","status":"backlog","priority":1}),
        );
        store
            .connection()
            .execute(
                "INSERT INTO evidence (task_id, type, data_json) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    "passed-task",
                    verification_gate::EVIDENCE_TYPE,
                    r#"{"request_id":"v1","state":"finished","outcome":"passed"}"#,
                ],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO evidence (task_id, type, data_json) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    "failed-task",
                    verification_gate::EVIDENCE_TYPE,
                    r#"{"request_id":"v2","state":"finished","outcome":"failed"}"#,
                ],
            )
            .unwrap();

        let res = run_at(&store, "{}", now).unwrap();
        assert_eq!(res.verification.checked, 2);
        assert_eq!(res.verification.failed, 1);
        assert_eq!(res.suggestions[0].id, "failed-task");
        assert_eq!(res.suggestions[1].id, "passed-task");
        assert!(res.suggestions[0].score > res.suggestions[1].score);
    }
}
