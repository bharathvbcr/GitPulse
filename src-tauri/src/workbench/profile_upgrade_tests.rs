//! Upgrading a real profile to the current dc-store schema (14; the 10 → 11
//! step archives Done tasks, 11 → 12 adds refinement proposals, 12 → 13 shortens
//! request receipts), end to end,
//! through the host GitPulse runs.
//!
//! Ignored by default: it needs a profile that was written by real use, which
//! a fixture cannot stand in for. Point `GITPULSE_PROFILE_COPY` at a COPY of
//! one (`sqlite3 -readonly <live> ".backup '<copy>'"`) and run
//!
//! ```text
//! GITPULSE_PROFILE_COPY=/path/to/copy.sqlite \
//!   cargo test --lib profile_upgrade -- --ignored --nocapture
//! ```
//!
//! The test copies that file again into a temporary directory and works only
//! there, and it refuses the live profile's own path: the upgrade is one-way,
//! so it must never be the thing that migrates a profile other hosts still
//! read at schema 10.
//!
//! Each expectation comes from the pre-upgrade file read directly, not from
//! the store being tested. The completion time in particular is recomputed
//! here from the revision history rather than by re-running the migration's
//! SQL, so a mistake in that SQL cannot agree with itself.
use crate::workbench::{Inner, WorkbenchState};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

const COPY_ENV: &str = "GITPULSE_PROFILE_COPY";
const PAGE: u64 = 100;

struct Before {
    version: i64,
    /// Live (not deleted) tasks: id → (status, revision).
    live: BTreeMap<String, (String, i64)>,
    deleted: BTreeMap<String, i64>,
    /// For each live Done task, when its current Done streak began.
    completed: BTreeMap<String, i64>,
    runs: Vec<String>,
}

fn read_before(path: &Path) -> Before {
    let db = Connection::open(path).unwrap();
    let version = db
        .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
        .unwrap();
    let mut live = BTreeMap::new();
    let mut deleted = BTreeMap::new();
    let mut rows = db
        .prepare("SELECT id, deleted, body FROM work_items")
        .unwrap();
    for row in rows
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
    {
        let (id, gone, body) = row.unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        let revision = body["revision"].as_i64().unwrap();
        if gone == 1 {
            deleted.insert(id, revision);
        } else {
            live.insert(id, (body["status"].as_str().unwrap().to_owned(), revision));
        }
    }
    // Every recorded revision of every task, oldest first.
    let mut history: BTreeMap<String, Vec<(i64, String, i64)>> = BTreeMap::new();
    let mut revs = db
        .prepare("SELECT entity_id, revision, body FROM work_revisions WHERE entity_type='item'")
        .unwrap();
    for row in revs
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .unwrap()
    {
        let (id, revision, body) = row.unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        history.entry(id).or_default().push((
            revision,
            body["status"].as_str().unwrap_or_default().to_owned(),
            body["updated_at"].as_i64().unwrap_or_default(),
        ));
    }
    let mut completed = BTreeMap::new();
    for (id, (status, _)) in &live {
        if status != "done" {
            continue;
        }
        let body: String = db
            .query_row("SELECT body FROM work_items WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        let updated_at = serde_json::from_str::<Value>(&body).unwrap()["updated_at"]
            .as_i64()
            .unwrap();
        // Walk back from the newest revision while it is Done; the streak
        // began at the oldest revision reached.
        let mut revisions = history.get(id).cloned().unwrap_or_default();
        revisions.sort_by_key(|(revision, _, _)| *revision);
        let streak = revisions
            .iter()
            .rev()
            .take_while(|(_, status, _)| status == "done")
            .map(|(_, _, at)| *at)
            .min();
        completed.insert(id.clone(), streak.unwrap_or(updated_at));
    }
    let runs = db
        .prepare("SELECT id FROM work_runs")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    Before {
        version,
        live,
        deleted,
        completed,
        runs,
    }
}

/// Every card a listing returns, following its cursor to the end.
fn list_all(host: &WorkbenchState, filter: Value) -> (Vec<Value>, u64) {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    let mut total;
    loop {
        let mut input = filter.clone();
        input["limit"] = json!(PAGE);
        input["query"] = json!("");
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = host.request("items.list", &input.to_string()).unwrap();
        total = page["total"].as_u64().unwrap();
        items.extend(page["items"].as_array().unwrap().iter().cloned());
        match page["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
        assert!(items.len() <= 100_000, "a listing that never ends");
    }
    (items, total)
}

#[test]
#[ignore = "needs GITPULSE_PROFILE_COPY: a copy of a real profile"]
fn a_real_profile_upgrades_to_the_current_schema_and_keeps_everything_it_held() {
    let source =
        std::env::var_os(COPY_ENV).expect("set GITPULSE_PROFILE_COPY to a copy of a profile");
    let source = Path::new(&source)
        .canonicalize()
        .expect("the profile copy exists");
    if let Ok(live) = crate::workbench::intake::default_profile_path() {
        if let Ok(live) = live.canonicalize() {
            assert_ne!(
                source, live,
                "refusing the live profile: point this at a copy"
            );
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    std::fs::copy(&source, &path).unwrap();
    let before = read_before(&path);
    assert!(
        (10..crate::workbench::WORKBENCH_SCHEMA).contains(&before.version),
        "expected a pre-upgrade profile below {}; the copy is at {}",
        crate::workbench::WORKBENCH_SCHEMA,
        before.version
    );

    let host = WorkbenchState(Arc::new(Inner {
        path: Some(path.clone()),
        ..Inner::default()
    }));
    // The first request opens the store, which runs the upgrade.
    let (archived, archived_total) =
        list_all(&host, json!({"archived": true, "order": "completed"}));
    let version: i64 = Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, crate::workbench::WORKBENCH_SCHEMA);

    // Every Done task, and only those, is in the archive, most recently
    // completed first, with the completion its own history records.
    let done: Vec<&String> = before.completed.keys().collect();
    assert_eq!(archived_total as usize, done.len());
    assert_eq!(archived.len(), done.len());
    let mut last = i64::MAX;
    for card in &archived {
        let id = card["id"].as_str().unwrap();
        let at = card["completed_at"]
            .as_i64()
            .unwrap_or_else(|| panic!("{id} archived with no completion time"));
        assert_eq!(Some(&at), before.completed.get(id), "{id}: completion time");
        assert!(at <= last, "{id}: archive out of completion order");
        last = at;
        assert_eq!(card["status"], "done");
        // Restating what the row meant spends no revision, so a host holding
        // the pre-upgrade revision can still save.
        assert_eq!(
            card["revision"].as_i64(),
            before.live.get(id).map(|(_, r)| *r),
            "{id}: revision moved"
        );
    }

    // The board holds everything else, each task once, none of it archived.
    let mut board = BTreeMap::new();
    for status in ["backlog", "ready", "in_progress", "review", "done"] {
        let (cards, total) = list_all(&host, json!({"status": status, "archived": false}));
        assert_eq!(
            total as usize,
            cards.len(),
            "{status}: total and pages disagree"
        );
        for card in cards {
            assert_eq!(card["archived"], false);
            assert_eq!(card["status"], status);
            assert!(
                board
                    .insert(card["id"].as_str().unwrap().to_owned(), ())
                    .is_none(),
                "a card listed twice"
            );
        }
    }
    let open: Vec<&String> = before
        .live
        .iter()
        .filter(|(_, (s, _))| s != "done")
        .map(|(id, _)| id)
        .collect();
    assert_eq!(board.len(), open.len(), "board lost or gained a task");
    assert!(open.iter().all(|id| board.contains_key(*id)));

    // Deleted tasks are listed apart, most recently changed first.
    let (gone, gone_total) = list_all(&host, json!({"deleted": true, "order": "updated"}));
    assert_eq!(gone_total as usize, before.deleted.len());
    assert!(gone
        .windows(2)
        .all(|w| w[0]["updated_at"].as_i64() >= w[1]["updated_at"].as_i64()));

    // Every run recorded before schema 11 still reads, with no model recorded.
    for id in &before.runs {
        let run = host
            .request("runs.get", &json!({"id": id}).to_string())
            .unwrap();
        assert!(
            run["item"].get("model_choice").is_none_or(Value::is_null),
            "{id}"
        );
    }

    // A brief renders for a task on each side.
    for id in [open.first().copied(), done.first().copied()]
        .into_iter()
        .flatten()
    {
        let revision = before.live[id].1;
        host.request(
            "items.brief.get",
            &json!({"id": id, "expected_revision": revision}).to_string(),
        )
        .unwrap_or_else(|error| panic!("{id}: brief: {error:?}"));
    }

    // A write that does not name the new fields keeps them: an archived Done
    // task stays archived with its completion time, an open one stays open.
    for id in [open.first().copied(), done.first().copied()]
        .into_iter()
        .flatten()
    {
        let task = host
            .request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        let mut write = serde_json::Map::new();
        for key in [
            "title",
            "description",
            "kind",
            "status",
            "priority",
            "labels",
            "acceptance_criteria",
            "repository_ids",
            "primary_repository_id",
            "position",
        ] {
            if !task[key].is_null() {
                write.insert(key.into(), task[key].clone());
            }
        }
        write.insert("id".into(), json!(id));
        write.insert("request_id".into(), json!(format!("upgrade-check-{id}")));
        write.insert("expected_revision".into(), task["revision"].clone());
        let saved = host
            .request("items.put", &Value::Object(write).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(
            saved["archived"], task["archived"],
            "{id}: archived changed by a write that did not name it"
        );
        assert_eq!(
            saved["completed_at"], task["completed_at"],
            "{id}: completion time moved"
        );
    }

    // A deleted task comes back with its id.
    if let Some((id, revision)) = before.deleted.iter().next() {
        host.request(
            "items.restore",
            &json!({"id": id, "request_id": "upgrade-restore", "expected_revision": revision})
                .to_string(),
        )
        .unwrap_or_else(|error| panic!("{id}: restore: {error:?}"));
        let back = host
            .request("items.get", &json!({"id": id}).to_string())
            .unwrap();
        assert_eq!(back["item"]["id"], json!(id));
    }

    // Opening the upgraded file again is a no-op, not a second migration.
    drop(host);
    let again = WorkbenchState(Arc::new(Inner {
        path: Some(path.clone()),
        ..Inner::default()
    }));
    let (_, total) = list_all(&again, json!({"archived": true}));
    assert!(total as usize >= done.len());

    eprintln!(
        "upgraded a real profile: {} live tasks ({} Done → archived, {} on the board), {} deleted, {} runs",
        before.live.len(),
        done.len(),
        open.len(),
        before.deleted.len(),
        before.runs.len()
    );
}

fn profile_version(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
        .unwrap()
}

fn host_on(path: &Path) -> WorkbenchState {
    WorkbenchState(Arc::new(Inner {
        path: Some(path.to_path_buf()),
        ..Inner::default()
    }))
}

fn list_inbox(host: &WorkbenchState) -> Result<Value, crate::workbench::WorkbenchError> {
    host.request(
        "items.list",
        &json!({"limit": PAGE, "query": "", "archived": false}).to_string(),
    )
}

/// The 11 → 12 and 12 → 13 steps, which a fixture can stand in for: they only
/// move the version (refinement proposals and short receipts add no table). A
/// profile Manvi's dc-store left at 13 is what a host built at 12 refuses, which
/// is why GitPulse vendors schema 13.
#[test]
fn a_schema_11_profile_upgrades_to_13_and_keeps_its_tasks() {
    let (_dir, path) = super::tests::profile();
    let repo = super::tests::git_repo();
    let created = {
        let store = dc_store::Store::open(&path).unwrap();
        let repository = super::tests::registered(&store, &repo);
        let placed = crate::workbench::intake::place(
            &store,
            &repository,
            &super::tests::task("gp-keep", "kept across 11 to 12"),
            false,
            crate::workbench::intake::now_millis(),
        )
        .unwrap();
        placed.item.unwrap()
    };
    assert_eq!(profile_version(&path), crate::workbench::WORKBENCH_SCHEMA);

    Connection::open(&path)
        .unwrap()
        .execute("UPDATE work_meta SET version=11 WHERE id=1", [])
        .unwrap();
    let upgraded = host_on(&path);
    let listed = list_inbox(&upgraded).unwrap();
    assert_eq!(profile_version(&path), crate::workbench::WORKBENCH_SCHEMA);
    let titles: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|card| card["title"].as_str())
        .collect();
    assert_eq!(titles, vec!["kept across 11 to 12"]);
    let after = upgraded
        .request("items.get", &json!({"id": created["id"]}).to_string())
        .unwrap();
    assert_eq!(
        after["item"]["revision"], created["revision"],
        "no revision spent"
    );
}

/// The hard fence: a profile newer than this build is refused and left as it
/// was, never opened and never rewritten.
#[test]
fn a_profile_newer_than_the_vendored_schema_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    drop(host_on(&path).request("items.list", &json!({"limit": 1, "query": ""}).to_string()));
    let newer = crate::workbench::WORKBENCH_SCHEMA + 1;
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE work_meta SET version=?1 WHERE id=1", [newer])
        .unwrap();

    let error = list_inbox(&host_on(&path)).unwrap_err();
    assert_eq!(error.code, "schema_unsupported", "{error:?}");
    assert_eq!(
        profile_version(&path),
        newer,
        "a refused profile is not rewritten"
    );
    let ro_err = host_on(&path)
        .open_readonly_upgraded()
        .expect_err("readonly gate must also refuse newer schema");
    assert_eq!(ro_err.code, "schema_unsupported", "{ro_err:?}");
    assert_eq!(profile_version(&path), newer);
}

/// Builds a genuine pre-v16 profile (schema 15): drops schema-17 tables
/// (`work_outbox`, `work_issue_sync`, `work_queue_members`, `work_queue`),
/// rewrites a live task's status to legacy `"inbox"` in `work_items`,
/// `work_revisions`, and `work_events`, and stamps `work_meta.version = 15`.
fn seed_real_pre_v16_profile(path: &Path) -> (String, i64) {
    let repo = super::tests::git_repo();
    let created = {
        let store = dc_store::Store::open(path).unwrap();
        let repository = super::tests::registered(&store, &repo);
        let placed = crate::workbench::intake::place(
            &store,
            &repository,
            &super::tests::task("gp-inbox-15", "legacy inbox task"),
            false,
            crate::workbench::intake::now_millis(),
        )
        .unwrap();
        placed.item.unwrap()
    };
    let item_id = created["id"].as_str().unwrap().to_owned();
    let revision = created["revision"].as_i64().unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS work_outbox;
         DROP TABLE IF EXISTS work_issue_sync;
         DROP TABLE IF EXISTS work_queue_members;
         DROP TABLE IF EXISTS work_queue;",
    )
    .unwrap();
    conn.execute(
        "UPDATE work_items SET body = json_set(body, '$.status', 'inbox') WHERE id = ?1",
        [&item_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE work_revisions SET body = json_set(body, '$.status', 'inbox') WHERE entity_type = 'item' AND entity_id = ?1",
        [&item_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE work_events SET payload = json_set(payload, '$.item.status', 'inbox') WHERE json_extract(payload, '$.item.id') = ?1",
        [&item_id],
    )
    .unwrap();
    conn.execute("UPDATE work_meta SET version = 15 WHERE id = 1", [])
        .unwrap();
    (item_id, revision)
}

#[test]
fn a_real_pre_v16_profile_migrates_inbox_to_backlog_creates_v17_tables_and_is_idempotent() {
    let (_dir, path) = super::tests::profile();
    let (item_id, revision) = seed_real_pre_v16_profile(&path);

    let conn = Connection::open(&path).unwrap();
    let queue_exists_before: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_queue')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !queue_exists_before,
        "fixture must not have schema-17 tables yet"
    );
    let status_before: String = conn
        .query_row(
            "SELECT status FROM work_items WHERE id=?1",
            [&item_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status_before, "inbox");
    drop(conn);

    // Upgrade via the real desktop host gate.
    let host = host_on(&path);
    let listed = list_inbox(&host).unwrap();
    assert_eq!(profile_version(&path), crate::workbench::WORKBENCH_SCHEMA);

    let items = listed["items"].as_array().unwrap();
    let card = items
        .iter()
        .find(|c| c["id"].as_str() == Some(item_id.as_str()))
        .expect("task survived 15 -> 16 -> 17 upgrade");
    assert_eq!(card["status"], "backlog", "inbox must migrate to backlog");
    assert_eq!(
        card["revision"].as_i64(),
        Some(revision),
        "status merge must not spend a revision"
    );

    // Verify all schema-17 tables were genuinely created by queue_outbox.sql.
    let conn = Connection::open(&path).unwrap();
    for table in [
        "work_queue",
        "work_queue_members",
        "work_issue_sync",
        "work_outbox",
    ] {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exists, "schema 17 migration must create {table}");
    }
    let rev_status: String = conn
        .query_row(
            "SELECT json_extract(body, '$.status') FROM work_revisions WHERE entity_type='item' AND entity_id=?1 ORDER BY revision DESC LIMIT 1",
            [&item_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rev_status, "backlog");
    drop(conn);

    // Reopening on a fresh WorkbenchState is an idempotent no-op.
    let again = host_on(&path);
    let after = again
        .request("items.get", &json!({"id": item_id}).to_string())
        .unwrap();
    assert_eq!(after["item"]["status"], "backlog");
    assert_eq!(after["item"]["revision"].as_i64(), Some(revision));
}

#[test]
fn first_launch_readonly_ipc_upgrades_pre_v17_profile_through_the_gate() {
    let (_dir, path) = super::tests::profile();
    let (item_id, _revision) = seed_real_pre_v16_profile(&path);
    // Simulate a v16 profile (status already backlog, no schema-17 tables).
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE work_items SET body = json_set(body, '$.status', 'backlog') WHERE id = ?1",
        [&item_id],
    )
    .unwrap();
    conn.execute("UPDATE work_meta SET version = 16 WHERE id = 1", [])
        .unwrap();
    drop(conn);

    // Calling a readonly IPC method (`items.lineage` / `verifications.board`) BEFORE any
    // writable `items.list` must run the backed-up upgrade gate instead of failing with
    // `schema_upgrade_required`.
    let host = host_on(&path);
    let lineage = host
        .request("items.lineage", &json!({"ids": [item_id]}).to_string())
        .expect("readonly IPC must succeed on first launch after upgrade");
    assert!(lineage.is_object());
    assert_eq!(profile_version(&path), crate::workbench::WORKBENCH_SCHEMA);
}

#[test]
fn failed_v16_to_v17_migration_rolls_back_cleanly_leaving_version_and_tasks_intact() {
    let (_dir, path) = super::tests::profile();
    let (item_id, _) = seed_real_pre_v16_profile(&path);
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE work_items SET body = json_set(body, '$.status', 'backlog') WHERE id = ?1",
        [&item_id],
    )
    .unwrap();
    conn.execute("UPDATE work_meta SET version = 16 WHERE id = 1", [])
        .unwrap();
    // Sabotage schema-17 DDL by creating a conflicting view named `work_queue` so
    // `CREATE INDEX work_queue_state_order ON work_queue(...)` fails inside the
    // migration transaction.
    conn.execute_batch("CREATE VIEW work_queue AS SELECT 1 AS id;")
        .unwrap();
    drop(conn);

    let err = list_inbox(&host_on(&path)).expect_err("sabotaged migration must fail");
    assert_eq!(err.code, "store_error", "{err:?}");
    assert_eq!(
        profile_version(&path),
        16,
        "failed migration must roll back work_meta.version to 16"
    );
    let conn = Connection::open(&path).unwrap();
    let outbox_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_outbox')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!outbox_exists, "partial schema-17 DDL must roll back");
    let task_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM work_items WHERE id=?1",
            [&item_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(task_count, 1, "existing task row must survive rollback");
}

#[test]
fn upgrading_pre_v16_profile_creates_diff_review_comments_table_and_persists_threads() {
    let (_dir, path) = super::tests::profile();
    let (item_id, _revision) = seed_real_pre_v16_profile(&path);

    // Ensure the legacy profile has no diff_review_comments table yet.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE IF EXISTS diff_review_comments;")
            .unwrap();
        let exists_before: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='diff_review_comments')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!exists_before);
    }

    // Opening via the host upgrades the workbench schema and creates diff_review_comments.
    let host = host_on(&path);
    let listed = list_inbox(&host).unwrap();
    assert!(listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"].as_str() == Some(item_id.as_str())));

    let created = crate::workbench::review_comments::add(
        &host,
        crate::workbench::review_comments::AddReviewCommentPayload {
            id: Some("upgrade-rc-1".into()),
            scope_key: "diff:/repo|HEAD|main".into(),
            repo_path: "/repo".into(),
            run_id: Some("run_upgrade".into()),
            file_path: "src/app.ts".into(),
            start_line: 12,
            end_line: Some(15),
            side: Some("new".into()),
            snippet: "+ const ok = true;".into(),
            note: "Persisted after schema upgrade".into(),
        },
    )
    .unwrap();
    assert_eq!(created.id, "upgrade-rc-1");
    drop(host);

    // Reopening on a fresh WorkbenchState preserves both migrated tasks and review comments.
    let reopened = host_on(&path);
    let rows = crate::workbench::review_comments::list(&reopened, "diff:/repo|HEAD|main").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "upgrade-rc-1");
    assert_eq!(rows[0].note, "Persisted after schema upgrade");
}
