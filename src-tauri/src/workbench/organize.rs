//! Native board organization over the in-process `dc_store::Store`.
//!
//! Proposes deterministic priority changes, column order, and duplicate groups
//! using batched SQL hydration over `work_item_links` and `work_items` (zero
//! N+1 `items.get` queries). Pure proposal-only: never mutates board state;
//! accepted rows go through revision-checked `items.put`.

use super::suggest::{
    batch_hydrate_links_and_descriptions, duplicate_loses, now_unix, plural, truncate_chars,
    BoardItem, OPEN_STATUSES,
};
use super::{query, WorkbenchError};
use dc_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const PAGE_SIZE: usize = 200;
const MAX_PAGES: usize = 10;

const ORDER_NOTE: &str = "Column order is priority, then due date, using the proposed priority. Priority first uses those two signals on the stored priority. Suggest next also weighs severity, blockers, age, and verification.";

const DIFFERS: [&str; 4] = ["severity", "blockers", "age", "verification"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrganizeInput {
    request_id: Option<String>,
    repository_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OrganizeChange {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) revision: i64,
    pub(crate) from: i32,
    pub(crate) to: i32,
    pub(crate) rule: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OrganizeOrder {
    pub(crate) status: String,
    pub(crate) ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OrganizeGroup {
    pub(crate) kind: String,
    pub(crate) keep: String,
    pub(crate) members: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OrganizeCoverage {
    pub(crate) read: usize,
    pub(crate) unread: usize,
    pub(crate) unhydrated: usize,
    pub(crate) unrevisioned: usize,
    pub(crate) complete: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) note: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct OrganizeResult {
    pub(crate) ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) request_id: String,
    pub(crate) generated_at: i64,
    pub(crate) method: String,
    pub(crate) changes: Vec<OrganizeChange>,
    pub(crate) order: Vec<OrganizeOrder>,
    pub(crate) groups: Vec<OrganizeGroup>,
    pub(crate) coverage: OrganizeCoverage,
    pub(crate) order_note: String,
    pub(crate) differs: Vec<String>,
}

fn invalid(message: &str) -> WorkbenchError {
    WorkbenchError::new("invalid_input", message)
}

fn short_text(value: &str) -> bool {
    value.len() <= 128
}

/// Validates and normalizes `tasks.organize` request parameters.
pub(crate) fn params(input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 4096 || !input.trim_start().starts_with('{') {
        return Err(invalid("An organise request is a JSON object under 4 KiB."));
    }
    let parsed: OrganizeInput = serde_json::from_str(input).map_err(|e| invalid(&e.to_string()))?;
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
    Ok(Value::Object(out))
}

/// Runs native board organization against `store` at the current wall clock.
pub(crate) fn run(store: &Store, input: &str) -> Result<Value, WorkbenchError> {
    let result = run_at(store, input, now_unix())?;
    serde_json::to_value(result)
        .map_err(|e| WorkbenchError::new("store_error", format!("encode organize result: {e}")))
}

pub(crate) fn run_at(
    store: &Store,
    input: &str,
    now: i64,
) -> Result<OrganizeResult, WorkbenchError> {
    let validated = params(input)?;
    let parsed: OrganizeInput =
        serde_json::from_value(validated).map_err(|e| invalid(&e.to_string()))?;
    let request_id = parsed.request_id.unwrap_or_default();
    let repo_id = parsed.repository_id.unwrap_or_default();

    let (mut items, unread, ended) = read_board_with_totals(store)?;
    batch_hydrate_links_and_descriptions(store, &mut items)?;

    let in_scope = |item: &BoardItem| repo_id.is_empty() || item.in_repository(&repo_id);
    let by_id: HashMap<&str, &BoardItem> = items.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut unblocks: HashMap<&str, i64> = HashMap::new();
    for item in &items {
        if let Some(links) = &item.links {
            for link in links {
                if link.kind != "blocks" || link.item_id.is_empty() || link.item_id == item.id {
                    continue;
                }
                if by_id.contains_key(link.item_id.as_str()) {
                    *unblocks.entry(item.id.as_str()).or_insert(0) += 1;
                }
            }
        }
    }

    let mut proposed: HashMap<&str, i32> = HashMap::new();
    let mut changes: Vec<OrganizeChange> = Vec::new();
    let mut unrevisioned = 0usize;
    let mut scoped = 0usize;
    let mut unhydrated = 0usize;

    for item in &items {
        if item.links.is_none() {
            unhydrated += 1;
        }
        proposed.insert(item.id.as_str(), item.priority_val());
        if !in_scope(item) {
            continue;
        }
        scoped += 1;
        if let Some((to, rule, reason)) = organize_target(
            item,
            unblocks.get(item.id.as_str()).copied().unwrap_or(0),
            now,
        ) {
            if to != item.priority_val() {
                if item.revision <= 0 {
                    unrevisioned += 1;
                    continue;
                }
                proposed.insert(item.id.as_str(), to);
                changes.push(OrganizeChange {
                    id: item.id.clone(),
                    title: truncate_chars(&item.title, 300),
                    status: item.status.clone(),
                    revision: item.revision,
                    from: item.priority_val(),
                    to,
                    rule: rule.to_owned(),
                    reason,
                });
            }
        }
    }

    let status_rank = |s: &str| -> usize {
        OPEN_STATUSES
            .iter()
            .position(|&st| st == s)
            .unwrap_or(OPEN_STATUSES.len())
    };
    changes.sort_by(|a, b| {
        status_rank(&a.status)
            .cmp(&status_rank(&b.status))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut order: Vec<OrganizeOrder> = Vec::new();
    for status in OPEN_STATUSES {
        let mut col: Vec<&BoardItem> = items
            .iter()
            .filter(|i| i.status == status && in_scope(i))
            .collect();
        if col.is_empty() {
            continue;
        }
        col.sort_by(|a, b| {
            proposed[a.id.as_str()]
                .cmp(&proposed[b.id.as_str()])
                .then_with(|| organize_due(a.due_at).cmp(&organize_due(b.due_at)))
                .then_with(|| a.id.cmp(&b.id))
        });
        order.push(OrganizeOrder {
            status: status.to_owned(),
            ids: col.into_iter().map(|i| i.id.clone()).collect(),
        });
    }

    let groups = organize_groups(&items, &by_id, &in_scope);
    let note = if !repo_id.is_empty() && unread > 0 {
        "The read cap is per column of the whole board, so some of the unread rows may belong to other repositories.".to_owned()
    } else {
        String::new()
    };

    Ok(OrganizeResult {
        ok: true,
        request_id,
        generated_at: now,
        method: "deterministic".to_owned(),
        changes,
        order,
        groups,
        coverage: OrganizeCoverage {
            read: scoped,
            unread,
            unhydrated,
            unrevisioned,
            complete: ended && unread == 0 && unhydrated == 0,
            note,
        },
        order_note: ORDER_NOTE.to_owned(),
        differs: DIFFERS.iter().map(|&s| s.to_owned()).collect(),
    })
}

fn organize_due(due: Option<i64>) -> i64 {
    match due {
        Some(d) if d > 0 => d,
        _ => i64::MAX,
    }
}

fn organize_target(
    item: &BoardItem,
    unblocks: i64,
    now: i64,
) -> Option<(i32, &'static str, String)> {
    let from = item.priority_val();
    let sev = item
        .severity
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if sev == "critical" && from > 0 {
        return Some((0, "severity_critical", "critical severity".to_owned()));
    }
    if sev == "high" && from > 1 {
        return Some((1, "severity_high", "high severity".to_owned()));
    }
    if let Some(due) = item.due_at.filter(|&d| d > 0 && d < now) {
        if from > 0 {
            let days = (now - due) / 86400;
            let detail = if days > 0 {
                format!("overdue by {}", plural(days, "day"))
            } else {
                "overdue by less than a day".to_owned()
            };
            if days >= 7 {
                return Some((0, "overdue", detail));
            }
            if from > 1 {
                return Some((1, "overdue", detail));
            }
        }
    }
    if let Some(due) = item.due_at.filter(|&d| d > 0) {
        let left = due - now;
        if (0..=2 * 86400).contains(&left) && from > 1 {
            return Some((1, "due_soon", "due within 2 days".to_owned()));
        }
    }
    if item.links.is_some() && unblocks >= 1 && from > 1 {
        return Some((
            1,
            "blocks_work",
            format!("blocks {}", plural(unblocks, "open task")),
        ));
    }
    if (from == 0 || from == 1) && item.status == "backlog" && item.links.is_some() && unblocks == 0
    {
        let no_due = item.due_at.is_none_or(|d| d <= 0);
        if no_due && sev != "critical" && sev != "high" && sev != "medium" && item.updated_at > 0 {
            let idle = now - item.updated_at;
            if idle >= 90 * 86400 {
                let days = idle / 86400;
                return Some((
                    from + 1,
                    "stale_high",
                    format!("untouched {days} days with no due date, severity, or blocked work"),
                ));
            }
        }
    }
    None
}

fn read_board_with_totals(store: &Store) -> Result<(Vec<BoardItem>, usize, bool), WorkbenchError> {
    let mut items = Vec::new();
    let mut unread = 0usize;
    let mut ended = true;
    let mut seen = HashSet::new();

    for status in OPEN_STATUSES {
        let mut cursor = String::new();
        let mut fetched = 0usize;
        let mut total: Option<usize> = None;
        let mut cut = false;

        for page in 0.. {
            if page == MAX_PAGES {
                cut = true;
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
            fetched += page_items.len();
            if let Some(t) = out.get("total").and_then(Value::as_u64) {
                total = Some(t as usize);
            }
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
                if let Some(t) = total {
                    if t < fetched {
                        return Err(WorkbenchError::new(
                            "unreadable_remainder",
                            format!(
                                "items.list total {t} is less than the {fetched} tasks already read"
                            ),
                        ));
                    }
                    if t > fetched {
                        unread += t - fetched;
                        ended = false;
                    }
                }
                break;
            }
            if next_cursor.is_empty() || next_cursor == cursor {
                cut = true;
                break;
            }
            cursor = next_cursor;
        }
        if cut {
            ended = false;
            match total {
                None => {
                    return Err(WorkbenchError::new(
                        "unreadable_remainder",
                        "items.list had more tasks and did not say how many, so the unread count would be a guess",
                    ));
                }
                Some(t) if t < fetched => {
                    return Err(WorkbenchError::new(
                        "unreadable_remainder",
                        format!(
                            "items.list total {t} is less than the {fetched} tasks already read"
                        ),
                    ));
                }
                Some(t) => {
                    unread += t - fetched;
                }
            }
        }
    }
    Ok((items, unread, ended))
}

fn organize_groups(
    items: &[BoardItem],
    by_id: &HashMap<&str, &BoardItem>,
    in_scope: &dyn Fn(&BoardItem) -> bool,
) -> Vec<OrganizeGroup> {
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in items {
        if let Some(links) = &item.links {
            for edge in links {
                if edge.kind != "duplicate_of" || edge.item_id.is_empty() || edge.item_id == item.id
                {
                    continue;
                }
                if !by_id.contains_key(edge.item_id.as_str()) {
                    continue;
                }
                adj.entry(item.id.clone())
                    .or_default()
                    .insert(edge.item_id.clone());
                adj.entry(edge.item_id.clone())
                    .or_default()
                    .insert(item.id.clone());
            }
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut groups: Vec<OrganizeGroup> = Vec::new();
    for id in adj.keys() {
        if seen.contains(id) {
            continue;
        }
        let mut members = Vec::new();
        let mut stack = vec![id.clone()];
        seen.insert(id.clone());
        while let Some(cur) = stack.pop() {
            members.push(cur.clone());
            if let Some(neighbors) = adj.get(&cur) {
                for next in neighbors {
                    if seen.insert(next.clone()) {
                        stack.push(next.clone());
                    }
                }
            }
        }
        if members.len() < 2 {
            continue;
        }
        members.sort();
        let scoped = members
            .iter()
            .any(|m| by_id.get(m.as_str()).is_some_and(|item| in_scope(item)));
        if !scoped {
            continue;
        }
        let keep = members
            .iter()
            .filter(|m| {
                by_id
                    .get(m.as_str())
                    .is_some_and(|item| !duplicate_loses(item, by_id))
            })
            .min()
            .cloned()
            .unwrap_or_else(|| members[0].clone());
        groups.push(OrganizeGroup {
            kind: "duplicate_of".to_owned(),
            keep,
            members,
        });
    }
    groups.sort_by(|a, b| a.keep.cmp(&b.keep));
    groups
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
    fn forwards_only_what_was_asked() {
        assert_eq!(params("{}").unwrap(), json!({}));
        assert_eq!(
            params(r#"{"repository_id":"r1","request_id":"q"}"#).unwrap(),
            json!({"repository_id":"r1","request_id":"q"})
        );
        assert_eq!(
            params(r#"{"request_id":"","repository_id":""}"#).unwrap(),
            json!({"request_id":"","repository_id":""})
        );
        let edge = format!(r#"{{"request_id":"{}"}}"#, "x".repeat(128));
        assert!(params(&edge).is_ok());
    }

    #[test]
    fn refuses_what_the_proposal_would_refuse() {
        for bad in [r#"{"limit":5}"#, r#"{"unknown":1}"#, "[]", ""] {
            assert_eq!(params(bad).unwrap_err().code, "invalid_input", "{bad}");
        }
        let long = format!(r#"{{"repository_id":"{}"}}"#, "x".repeat(129));
        assert_eq!(params(&long).unwrap_err().code, "invalid_input");
        let huge = format!(r#"{{"request_id":"{}"}}"#, "x".repeat(5000));
        assert_eq!(params(&huge).unwrap_err().code, "invalid_input");
    }

    #[test]
    fn native_organize_proposes_rules_order_and_duplicate_groups_without_mutating() {
        let (_d, store) = open_store();
        let now = 1_750_000_000_i64;
        put_item(
            &store,
            json!({"id":"crit","request_id":"c1","expected_revision":0,"title":"Outage","status":"backlog","priority":2,"severity":"critical"}),
        );
        put_item(
            &store,
            json!({"id":"blocker","request_id":"c2","expected_revision":0,"title":"Blocker","status":"backlog","priority":3,"links":[{"kind":"blocks","item_id":"crit"}]}),
        );
        put_item(
            &store,
            json!({"id":"dup-1","request_id":"c3","expected_revision":0,"title":"Keep me","status":"ready","priority":2}),
        );
        put_item(
            &store,
            json!({"id":"dup-2","request_id":"c4","expected_revision":0,"title":"Duplicate","status":"ready","priority":2,"links":[{"kind":"duplicate_of","item_id":"dup-1"}]}),
        );

        let rev_before: i64 = store
            .connection()
            .query_row("SELECT SUM(revision) FROM work_items", [], |r| r.get(0))
            .unwrap();

        let res = run_at(&store, r#"{"request_id":"org-1"}"#, now).unwrap();
        assert!(res.ok);
        assert_eq!(res.method, "deterministic");
        assert!(res.coverage.complete);
        assert_eq!(res.coverage.unhydrated, 0);

        // Two proposed priority changes: crit -> 0 (severity_critical), blocker -> 1 (blocks_work).
        assert_eq!(res.changes.len(), 2);
        let crit_change = res.changes.iter().find(|c| c.id == "crit").unwrap();
        assert_eq!(crit_change.to, 0);
        assert_eq!(crit_change.rule, "severity_critical");
        let blocker_change = res.changes.iter().find(|c| c.id == "blocker").unwrap();
        assert_eq!(blocker_change.to, 1);
        assert_eq!(blocker_change.rule, "blocks_work");

        // Column order puts crit (proposed 0) before blocker (proposed 1).
        let backlog = res.order.iter().find(|o| o.status == "backlog").unwrap();
        assert_eq!(backlog.ids, vec!["crit", "blocker"]);

        // Duplicate group keeps dup-1.
        assert_eq!(res.groups.len(), 1);
        assert_eq!(res.groups[0].keep, "dup-1");
        assert_eq!(res.groups[0].members, vec!["dup-1", "dup-2"]);

        // Proposal-only: store revisions unchanged.
        let rev_after: i64 = store
            .connection()
            .query_row("SELECT SUM(revision) FROM work_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rev_before, rev_after);
    }
}
