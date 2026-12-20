// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use serde_json::json;
use std::sync::atomic::AtomicUsize;

fn report() -> Value {
    json!({"ok": true, "item": {
        "receipts": {"deleted": 3, "eligible": 5, "truncated": true},
        "events": {"deleted": 1, "eligible": 1, "truncated": false},
        "revisions": {"deleted": 0, "eligible": 0, "truncated": false}}})
}

fn profile() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    std::fs::write(&path, b"").unwrap();
    (dir, path)
}

#[test]
fn a_pass_runs_at_most_once_per_window_and_again_after_it() {
    let (_d, path) = profile();
    let running = AtomicBool::new(false);
    let calls = AtomicUsize::new(0);
    let go = |now| {
        run_once(&path, &running, now, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(report())
        })
    };
    let first = go(1_000_000);
    assert_eq!(
        first,
        Outcome::Ran(
            "receipts deleted=3 eligible=5 truncated=true; events deleted=1 eligible=1 truncated=false; revisions deleted=0 eligible=0 truncated=false".into()
        )
    );
    assert_eq!(go(1_000_000 + 60), Outcome::NotDue);
    assert_eq!(go(1_000_000 + WINDOW.as_secs() - 1), Outcome::NotDue);
    assert!(matches!(go(1_000_000 + WINDOW.as_secs()), Outcome::Ran(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_failure_is_surfaced_and_retried_next_window_not_every_tick() {
    let (_d, path) = profile();
    let running = AtomicBool::new(false);
    let failed = run_once(&path, &running, 5_000_000, || Err("disk full".into()));
    assert_eq!(failed, Outcome::Failed("disk full".into()));
    let calls = AtomicUsize::new(0);
    let again = run_once(&path, &running, 5_000_060, || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(report())
    });
    assert_eq!(again, Outcome::NotDue);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let next = run_once(&path, &running, 5_000_000 + WINDOW.as_secs(), || {
        Ok(report())
    });
    assert!(matches!(next, Outcome::Ran(_)), "{next:?}");
}

#[test]
fn an_answer_without_counts_is_a_failure_not_a_pass() {
    let (_d, path) = profile();
    let outcome = run_once(&path, &AtomicBool::new(false), 1, || {
        Ok(json!({"ok": true}))
    });
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

#[test]
fn it_never_runs_beside_itself() {
    let (_d, path) = profile();
    let running = AtomicBool::new(false);
    let calls = AtomicUsize::new(0);
    let inner = run_once(&path, &running, 1, || {
        // A second caller while this pass is running.
        let nested = run_once(&path, &running, 1, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(report())
        });
        assert_eq!(nested, Outcome::Busy);
        Ok(report())
    });
    assert!(matches!(inner, Outcome::Ran(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!running.load(Ordering::SeqCst), "the flag is released");
    // Concurrent threads: exactly one pass runs.
    let (_d2, path2) = profile();
    let running = Arc::new(AtomicBool::new(false));
    let passes = Arc::new(AtomicUsize::new(0));
    // The pass that runs holds until the other seven have been told it is
    // busy, so the overlap is guaranteed rather than a bet that eight thread
    // starts all land inside a fixed pause.
    let busy = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (path, running, passes, busy) =
                (path2.clone(), running.clone(), passes.clone(), busy.clone());
            std::thread::spawn(move || {
                let outcome = run_once(&path, &running, 9, || {
                    passes.fetch_add(1, Ordering::SeqCst);
                    assert!(
                        crate::test_support::wait_until(Duration::from_secs(30), || {
                            busy.load(Ordering::SeqCst) == 7
                        }),
                        "the other seven callers were never refused while the pass ran"
                    );
                    Ok(report())
                });
                if outcome == Outcome::Busy {
                    busy.fetch_add(1, Ordering::SeqCst);
                }
                outcome
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(passes.load(Ordering::SeqCst), 1);
    assert_eq!(busy.load(Ordering::SeqCst), 7);
}

#[test]
fn it_never_creates_a_profile_and_a_clock_set_back_does_not_wedge_it() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("workbench.sqlite");
    let outcome = run_once(&missing, &AtomicBool::new(false), 1, || Ok(report()));
    assert_eq!(outcome, Outcome::NoProfile);
    assert!(!missing.exists() && !stamp_path(&missing).exists());

    let (_d, path) = profile();
    std::fs::write(stamp_path(&path), (10 * WINDOW.as_secs()).to_string()).unwrap();
    assert!(
        due(&stamp_path(&path), 1_000),
        "a stamp far in the future is due"
    );
    std::fs::write(stamp_path(&path), "not a number").unwrap();
    assert!(due(&stamp_path(&path), 1_000));
}

#[test]
fn a_real_profile_compacts_through_store_compact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    let store = dc_store::Store::open(&path).unwrap();
    let outcome = run_once(&path, &AtomicBool::new(false), now_secs(), || {
        super::super::query(&store, "store.compact", "{}").map_err(|e| e.message)
    });
    assert!(matches!(outcome, Outcome::Ran(_)), "{outcome:?}");
}

/// The loop's clock must agree with the one `tick` used to keep: a look when
/// none has been made, none until a whole window has passed, one at exactly it.
#[test]
fn the_check_clock_is_due_first_then_exactly_at_the_window() {
    let start = Instant::now();
    let mut retention = Retention::new();
    assert_eq!(retention.next_check_in(start), Duration::ZERO);
    assert!(retention.due_to_check(start), "the first look is due");
    assert_eq!(retention.next_check_in(start), CHECK_EVERY);
    let almost = start + CHECK_EVERY - Duration::from_nanos(1);
    assert_eq!(retention.next_check_in(almost), Duration::from_nanos(1));
    assert!(!retention.due_to_check(almost), "a nanosecond early");
    assert_eq!(retention.next_check_in(start + CHECK_EVERY), Duration::ZERO);
    assert!(retention.due_to_check(start + CHECK_EVERY), "exactly due");
    assert_eq!(
        retention.next_check_in(start + CHECK_EVERY),
        CHECK_EVERY,
        "a look restarts the window"
    );
}

#[test]
fn the_check_clock_survives_a_clock_that_reads_earlier_and_a_huge_jump() {
    let start = Instant::now() + Duration::from_secs(3600);
    let mut retention = Retention::new();
    assert!(retention.due_to_check(start));
    // A reading before the last look: not due, and a full window still to go
    // rather than an underflow.
    let before = start - Duration::from_secs(3600);
    assert!(!retention.due_to_check(before));
    assert_eq!(retention.next_check_in(before), CHECK_EVERY);
    // A suspend that lasted days: due once, then not again at the same reading.
    let later = start + Duration::from_secs(5 * 86_400);
    assert_eq!(retention.next_check_in(later), Duration::ZERO);
    assert!(retention.due_to_check(later));
    assert!(!retention.due_to_check(later), "one look per window");
    assert_eq!(retention.next_check_in(later), CHECK_EVERY);
}

#[test]
fn tick_defers_under_background_load_without_stamping() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("workbench.sqlite");
    let store = dc_store::Store::open(&profile).unwrap();
    drop(store);

    let host = WorkbenchState::for_profile(&profile);
    let mut retention = Retention::new();
    retention.tick_with_shed(&host, || crate::sysload::Shed {
        background: true,
        reactive: false,
        cause: Some(crate::sysload::Binding::MemoryPressure),
    });

    assert!(
        !stamp_path(&profile).exists(),
        "deferring under host load must not stamp the 24h compaction window"
    );
    assert!(
        !retention.running.load(Ordering::Acquire),
        "deferring under host load must not start compaction"
    );
}

#[test]
fn evidence_retention_prunes_oldest_rows_keeping_newest_and_bounds_per_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    let _store = dc_store::Store::open(&path).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    for i in 0..25 {
        conn.execute(
            "INSERT INTO evidence (type, task_id, data_json) VALUES ('work.verify.task', ?1, '{\"ok\":true}')",
            [format!("task-{i}")],
        )
        .unwrap();
    }
    drop(conn);

    // Keep newest 10, cap deletion to 8 per pass -> 15 eligible, 8 deleted, truncated=true.
    let (deleted, eligible, truncated) = prune_evidence_rows(&path, 10, 8).unwrap();
    assert_eq!((deleted, eligible, truncated), (8, 15, true));

    // Second pass deletes the remaining 7 eligible rows -> truncated=false.
    let (deleted2, eligible2, truncated2) = prune_evidence_rows(&path, 10, 8).unwrap();
    assert_eq!((deleted2, eligible2, truncated2), (7, 7, false));

    let conn = rusqlite::Connection::open(&path).unwrap();
    let remaining: i64 = conn
        .query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))
        .unwrap();
    let oldest_kept: String = conn
        .query_row(
            "SELECT task_id FROM evidence ORDER BY id ASC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 10);
    assert_eq!(oldest_kept, "task-15");
}

#[test]
fn compact_and_reclaim_reports_evidence_counts_and_runs_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    let _store = dc_store::Store::open(&path).unwrap();
    let report = compact_and_reclaim(&path).unwrap();
    let text = summary(&report).unwrap();
    assert!(
        text.contains("evidence deleted=0 eligible=0 truncated=false"),
        "{text}"
    );
}

#[test]
fn retention_refuses_newer_and_unupgraded_workbench_schemas_without_deleting_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    // Initialize workbench tables (`work_meta` at WORKBENCH_SCHEMA).
    let host = super::super::WorkbenchState::for_profile(&path);
    host.board_request("items.list", r#"{"limit":1,"query":""}"#)
        .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    for i in 0..20 {
        conn.execute(
            "INSERT INTO evidence (type, task_id, data_json) VALUES ('work.verify.task', ?1, '{\"ok\":true}')",
            [format!("task-{i}")],
        )
        .unwrap();
    }
    // 1. Newer schema (`WORKBENCH_SCHEMA + 1`): must fail closed with zero rows deleted.
    let newer = super::super::WORKBENCH_SCHEMA + 1;
    conn.execute("UPDATE work_meta SET version = ?1 WHERE id = 1", [newer])
        .unwrap();
    drop(conn);

    let prune_err = prune_evidence_rows(&path, 5, 100)
        .expect_err("prune_evidence_rows must refuse newer schema");
    assert!(
        prune_err.contains("newer than this build supports"),
        "{prune_err}"
    );
    let compact_err =
        compact_and_reclaim(&path).expect_err("compact_and_reclaim must refuse newer schema");
    assert!(
        compact_err.contains("newer than this build supports"),
        "{compact_err}"
    );

    let conn = rusqlite::Connection::open(&path).unwrap();
    let remaining: i64 = conn
        .query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        remaining, 20,
        "newer schema profile must not have rows deleted"
    );

    // 2. Un-upgraded older schema (`WORKBENCH_SCHEMA - 1`): must refuse without silently upgrading.
    let older = super::super::WORKBENCH_SCHEMA - 1;
    conn.execute("UPDATE work_meta SET version = ?1 WHERE id = 1", [older])
        .unwrap();
    drop(conn);

    let older_err = compact_and_reclaim(&path)
        .expect_err("compact_and_reclaim must refuse un-upgraded profile");
    assert!(older_err.contains("requires upgrade"), "{older_err}");
    let conn = rusqlite::Connection::open(&path).unwrap();
    let still_older: i64 = conn
        .query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        still_older, older,
        "retention must never trigger unbacked-up upgrade"
    );
    let still_remaining: i64 = conn
        .query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))
        .unwrap();
    assert_eq!(still_remaining, 20);
}

#[test]
fn retention_helpers_never_create_a_missing_profile() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.sqlite");
    assert!(prune_evidence_rows(&missing, 5, 10).is_err());
    assert!(freelist_needs_vacuum(&missing).is_err());
    assert!(compact_and_reclaim(&missing).is_err());
    assert!(
        !missing.exists(),
        "retention must never create a profile file"
    );
}

#[test]
fn retention_refuses_newer_profile_read_only_without_switching_journal_mode_to_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    let host = super::super::WorkbenchState::for_profile(&path);
    host.board_request("items.list", r#"{"limit":1,"query":""}"#)
        .unwrap();
    drop(host);
    // Put the profile into rollback-journal (DELETE) mode and bump work_meta to newer version.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "delete");
        conn.execute(
            "UPDATE work_meta SET version = ?1 WHERE id = 1",
            [super::super::WORKBENCH_SCHEMA + 1],
        )
        .unwrap();
    }
    let err = compact_and_reclaim(&path)
        .expect_err("compact_and_reclaim must refuse newer workbench schema");
    assert!(err.contains("newer than this build supports"), "{err}");

    let conn =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mode_after: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        mode_after.to_ascii_lowercase(),
        "delete",
        "read-only pre-check must refuse before Store::prepare switches journal_mode to WAL"
    );
}
