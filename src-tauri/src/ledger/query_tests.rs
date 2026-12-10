//! Filtered, ordered ledger reads: every filter is served by an index, a
//! newest-first read stops at its limit, and the page says whether more follow.

use super::*;
use std::time::Instant;

fn repo_dir() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().to_str().unwrap().to_string();
    (dir, repo)
}

/// `rows` events, in one transaction, varied across every filtered column.
/// Written by SQL rather than [`append`] so a 45 000-row ledger builds in a
/// moment; the columns are the ones `append` fills for the same shapes.
fn fill(repo: &str, rows: usize) {
    with_conn(repo, |conn| {
        let stored_repo = redact::text(&canonical_repo(repo));
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| LedgerError::new("t", e.to_string()))?;
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO events (ulid, ts_utc, repo_path, worktree_path, actor_kind,
                                         session_id, task_id, action, object, outcome, after_ref)
                     VALUES (?1, ?2, ?3, ?4, 'agent', ?5, ?6, ?7, ?8, 'ok', ?9)",
                )
                .map_err(|e| LedgerError::new("t", e.to_string()))?;
            for n in 0..rows {
                insert
                    .execute(params![
                        format!("{n:026}"),
                        // One minute per row, fixed width, so `ts_utc` orders like `id`.
                        format!(
                            "2026-01-{:02}T{:02}:{:02}:00.000Z",
                            1 + n / 1440 % 28,
                            n / 60 % 24,
                            n % 60
                        ),
                        stored_repo,
                        format!("/w/{}", n % 5),
                        (n % 4 != 0).then(|| format!("S{}", n % 4)),
                        (n % 2 == 0).then(|| format!("T{}", n % 7)),
                        format!("session.{}", ["command", "stop", "start"][n % 3]),
                        format!("obj-{n}"),
                        (n % 10 == 0).then(|| format!("{n:040x}")),
                    ])
                    .map_err(|e| LedgerError::new("t", e.to_string()))?;
            }
        }
        tx.commit()
            .map_err(|e| LedgerError::new("t", e.to_string()))
    })
    .unwrap();
}

fn page(repo: &str, query: &EventQuery) -> EventPage {
    query_readonly_page(repo, query, PAGE_MAX_BYTES)
        .unwrap()
        .expect("a ledger")
}

fn ids(page: &EventPage) -> Vec<i64> {
    page.events.iter().map(|event| event.id).collect()
}

#[test]
fn newest_first_with_a_limit_is_the_newest_rows_and_says_more_follow() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 100);
    let newest = page(
        &repo,
        &EventQuery {
            limit: 5,
            descending: true,
            ..EventQuery::default()
        },
    );
    assert_eq!(ids(&newest), vec![100, 99, 98, 97, 96]);
    assert!(newest.more && !newest.byte_capped);

    // The cursor of a newest-first read is an upper bound: continuing from the
    // lowest id returned gives the next-older rows with nothing repeated.
    let older = page(
        &repo,
        &EventQuery {
            limit: 5,
            descending: true,
            before: Some(96),
            ..EventQuery::default()
        },
    );
    assert_eq!(ids(&older), vec![95, 94, 93, 92, 91]);

    let last = page(
        &repo,
        &EventQuery {
            limit: 5,
            descending: true,
            before: Some(6),
            ..EventQuery::default()
        },
    );
    assert_eq!(ids(&last), vec![5, 4, 3, 2, 1]);
    assert!(!last.more, "an exactly-full final page is not truncated");
}

#[test]
fn oldest_first_is_unchanged_by_the_new_query() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 30);
    let first = page(
        &repo,
        &EventQuery {
            limit: 10,
            ..EventQuery::default()
        },
    );
    assert_eq!(ids(&first), (1..=10).collect::<Vec<_>>());
    assert!(first.more);
    let rest = page(
        &repo,
        &EventQuery {
            after: 10,
            limit: 50,
            ..EventQuery::default()
        },
    );
    assert_eq!(ids(&rest), (11..=30).collect::<Vec<_>>());
    assert!(!rest.more);
}

fn every_event(repo: &str) -> Vec<LedgerEvent> {
    page(
        repo,
        &EventQuery {
            limit: 1000,
            ..EventQuery::default()
        },
    )
    .events
}

#[test]
fn each_filter_returns_exactly_the_matching_rows_in_either_order() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 400);
    let all = every_event(&repo);
    type Select = fn(&LedgerEvent) -> bool;
    let cases: Vec<(EventQuery, Select)> = vec![
        (
            EventQuery {
                action: Some("session.stop".into()),
                ..EventQuery::default()
            },
            |e| e.action == "session.stop",
        ),
        (
            EventQuery {
                object: Some("obj-77".into()),
                ..EventQuery::default()
            },
            |e| e.object.as_deref() == Some("obj-77"),
        ),
        (
            EventQuery {
                worktree_path: Some("/w/3".into()),
                ..EventQuery::default()
            },
            |e| e.worktree_path.as_deref() == Some("/w/3"),
        ),
        (
            EventQuery {
                task_id: Some("T4".into()),
                ..EventQuery::default()
            },
            |e| e.task_id.as_deref() == Some("T4"),
        ),
        (
            EventQuery {
                session_id: Some("S2".into()),
                ..EventQuery::default()
            },
            |e| e.session_id.as_deref() == Some("S2"),
        ),
        (
            EventQuery {
                after_ref: Some(format!("{:040x}", 120)),
                ..EventQuery::default()
            },
            |e| e.after_ref.as_deref() == Some(&format!("{:040x}", 120)),
        ),
        (
            EventQuery {
                since_ts: Some("2026-01-01T03:00:00.000Z".into()),
                ..EventQuery::default()
            },
            |e| e.ts_utc.as_str() >= "2026-01-01T03:00:00.000Z",
        ),
        (
            EventQuery {
                action: Some("session.command".into()),
                task_id: Some("T4".into()),
                session_id: Some("S2".into()),
                ..EventQuery::default()
            },
            |e| {
                e.action == "session.command"
                    && e.task_id.as_deref() == Some("T4")
                    && e.session_id.as_deref() == Some("S2")
            },
        ),
    ];
    for (query, select) in cases {
        let expected: Vec<i64> = all.iter().filter(|e| select(e)).map(|e| e.id).collect();
        assert!(
            !expected.is_empty(),
            "{query:?} selects nothing: a vacuous case"
        );
        for descending in [false, true] {
            let got = page(
                &repo,
                &EventQuery {
                    limit: 1000,
                    descending,
                    ..query.clone()
                },
            );
            let mut want = expected.clone();
            if descending {
                want.reverse();
            }
            assert_eq!(ids(&got), want, "{query:?} descending={descending}");
        }
    }
}

#[test]
fn a_filtered_page_is_bounded_and_continues_by_cursor() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 400);
    let query = EventQuery {
        action: Some("session.stop".into()),
        limit: 7,
        descending: true,
        ..EventQuery::default()
    };
    let first = page(&repo, &query);
    assert_eq!(first.events.len(), 7);
    assert!(first.more);
    let second = page(
        &repo,
        &EventQuery {
            before: first.events.last().map(|e| e.id),
            ..query
        },
    );
    assert!(ids(&second)
        .iter()
        .all(|id| *id < *ids(&first).last().unwrap()));
    assert!(second.events.iter().all(|e| e.action == "session.stop"));
}

#[test]
fn every_indexed_filter_is_served_by_its_index_and_the_rest_walk_the_key_to_their_limit() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 2_000);
    let cases = [
        (
            EventQuery {
                since_ts: Some("2026-01-02T09:18:00.000Z".into()),
                ..EventQuery::default()
            },
            "idx_events_ts",
        ),
        (
            EventQuery {
                action: Some("session.stop".into()),
                ..EventQuery::default()
            },
            "idx_events_action",
        ),
        (
            EventQuery {
                task_id: Some("T4".into()),
                ..EventQuery::default()
            },
            "idx_events_task",
        ),
        (
            EventQuery {
                session_id: Some("S2".into()),
                ..EventQuery::default()
            },
            "idx_events_session",
        ),
    ];
    with_conn(&repo, |conn| {
        for (query, index) in &cases {
            for descending in [false, true] {
                let plan = explain_query(
                    conn,
                    &EventQuery {
                        descending,
                        limit: 5,
                        ..query.clone()
                    },
                );
                let text = plan.join(" | ");
                assert!(
                    text.contains(index),
                    "{index} descending={descending}: {text}"
                );
                assert!(
                    plan.iter().all(|step| !step.starts_with("SCAN")),
                    "{index} descending={descending} scans: {text}"
                );
            }
        }
        // `object`, `worktree_path` and `after_ref` have no index of their own
        // (each would cost every append): they walk the primary key and stop at
        // `limit` matches, so none of them sorts and none uses an index meant
        // for something else.
        for query in [
            EventQuery {
                object: Some("obj-77".into()),
                ..EventQuery::default()
            },
            EventQuery {
                worktree_path: Some("/w/3".into()),
                ..EventQuery::default()
            },
            EventQuery {
                after_ref: Some("x".into()),
                ..EventQuery::default()
            },
        ] {
            let plan = explain_query(
                conn,
                &EventQuery {
                    descending: true,
                    limit: 5,
                    ..query.clone()
                },
            );
            let text = plan.join(" | ");
            assert_eq!(
                plan,
                vec!["SEARCH events USING INTEGER PRIMARY KEY (rowid>?)".to_string()],
                "{query:?}: {text}"
            );
        }
        // The unfiltered newest-N read is a seek on the primary key, with the
        // LIMIT in the statement.
        let newest = explain_query(
            conn,
            &EventQuery {
                descending: true,
                limit: 5,
                ..EventQuery::default()
            },
        );
        assert!(
            newest
                .iter()
                .all(|step| step.starts_with("SEARCH") && !step.contains("TEMP B-TREE")),
            "{newest:?}"
        );
        let (sql, _) = EventQuery {
            descending: true,
            limit: 5,
            ..EventQuery::default()
        }
        .sql(6, SincePlan::Planner, true);
        assert!(sql.contains("ORDER BY id DESC LIMIT ?"), "{sql}");
        Ok(())
    })
    .unwrap();
}

/// A ledger written before these two indexes existed gains them the next time a
/// writer opens it, by the same additive `CREATE INDEX IF NOT EXISTS` batch
/// that creates the rest.
#[test]
fn an_older_ledger_gains_the_indexes_on_the_next_writable_open() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 10);
    with_conn(&repo, |conn| {
        conn.execute_batch("DROP INDEX idx_events_ts; DROP INDEX idx_events_action;")
            .map_err(|e| LedgerError::new("t", e.to_string()))
    })
    .unwrap();
    tests_support::reset_registry_for(&repo);
    let names: Vec<String> = with_conn(&repo, |conn| {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index'")
            .map_err(|e| LedgerError::new("t", e.to_string()))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| LedgerError::new("t", e.to_string()))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| LedgerError::new("t", e.to_string()))
    })
    .unwrap();
    for index in ["idx_events_ts", "idx_events_action"] {
        assert!(names.iter().any(|name| name == index), "{index}: {names:?}");
    }
}

/// Newest-5 on a 45 000-row ledger: the old way (page oldest-first until the
/// history is exhausted, then keep the last five) against one newest-first
/// read with a limit. Interleaved A/B, minimum of N. Run with:
/// `cargo test --manifest-path src-tauri/Cargo.toml --release --lib -- --ignored --nocapture ledger::query_tests::bench`
#[test]
#[ignore = "benchmark: prints timings, asserts only that the newest-first read is not slower"]
fn bench_newest_five_on_a_45k_row_ledger() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 45_000);
    let paged = || {
        let mut cursor = 0;
        let mut last = Vec::new();
        loop {
            let (events, _) = tail_readonly_page(&repo, cursor, 1000, PAGE_MAX_BYTES)
                .unwrap()
                .unwrap();
            let Some(tip) = events.last().map(|event| event.id) else {
                break;
            };
            cursor = tip;
            last = events;
        }
        last.split_off(last.len() - 5)
    };
    let indexed = || {
        page(
            &repo,
            &EventQuery {
                limit: 5,
                descending: true,
                ..EventQuery::default()
            },
        )
        .events
    };
    let (mut best_paged, mut best_indexed) = (u128::MAX, u128::MAX);
    for _ in 0..7 {
        let started = Instant::now();
        let old = paged();
        best_paged = best_paged.min(started.elapsed().as_micros());
        let started = Instant::now();
        let mut new = indexed();
        best_indexed = best_indexed.min(started.elapsed().as_micros());
        new.reverse();
        assert_eq!(
            old.iter().map(|e| e.id).collect::<Vec<_>>(),
            new.iter().map(|e| e.id).collect::<Vec<_>>()
        );
    }
    println!(
        "newest-5 on 45000 rows: paged-oldest-first min {best_paged} us, newest-first limit 5 min {best_indexed} us"
    );
    assert!(best_indexed <= best_paged);
}

/// `{order: desc, limit, since_ts}` reads only `limit` rows however old
/// `since_ts` is: with many matches it walks the primary key from the newest id
/// (no sort), and with few it takes them from the index.
#[test]
fn newest_first_since_ts_reads_limit_rows_not_every_row_since() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 900);
    let desc = |since: &str, limit: u32| EventQuery {
        descending: true,
        limit,
        since_ts: Some(since.into()),
        ..EventQuery::default()
    };
    with_conn(&repo, |conn| {
        // Old since_ts, thousands of matches: primary-key walk, no sort.
        let plan = explain_query(conn, &desc("2000-01-01T00:00:00.000Z", 5));
        assert_eq!(
            plan,
            vec!["SEARCH events USING INTEGER PRIMARY KEY (rowid>?)".to_string()],
            "{plan:?}"
        );
        // Recent since_ts, matches below the limit: the index, never a scan.
        let plan = explain_query(conn, &desc("2026-01-01T14:58:00.000Z", 5));
        assert!(
            plan.iter().any(|step| step.contains("idx_events_ts"))
                && plan.iter().all(|step| !step.starts_with("SCAN")),
            "{plan:?}"
        );
        // Oldest first: the index.
        let plan = explain_query(
            conn,
            &EventQuery {
                since_ts: Some("2026-01-01T03:00:00.000Z".into()),
                ..EventQuery::default()
            },
        );
        assert!(
            plan.iter().any(|step| step.contains("idx_events_ts")),
            "{plan:?}"
        );
        Ok(())
    })
    .unwrap();
    // And the answers are the newest rows, whichever plan served them.
    for since in [
        "2000-01-01T00:00:00.000Z",
        "2026-01-01T14:58:00.000Z",
        "2099-01-01T00:00:00.000Z",
    ] {
        let got = page(&repo, &desc(since, 5));
        let expected: Vec<i64> = every_event(&repo)
            .iter()
            .rev()
            .filter(|e| e.ts_utc.as_str() >= since)
            .take(5)
            .map(|e| e.id)
            .collect();
        assert_eq!(ids(&got), expected, "since {since}");
    }
}

/// Append cost by index: 10 000 real appends into a fresh ledger per
/// configuration, configurations rotated each round so no one always runs
/// first, minimum of 5 rounds. Run alone:
/// `GITPULSE_TEST_WRITE_BUDGET=0 cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --nocapture ledger::query_tests::bench_append`
#[test]
#[ignore = "benchmark: 200 000 real appends; run alone with GITPULSE_TEST_WRITE_BUDGET=0"]
fn bench_append_cost_by_index() {
    let configs: [(&str, &[&str]); 4] = [
        ("none", &["idx_events_ts", "idx_events_action"]),
        ("ts only", &["idx_events_action"]),
        ("action only", &["idx_events_ts"]),
        ("ts + action", &[]),
    ];
    let rows = 10_000;
    let mut best = [std::time::Duration::MAX; 4];
    for round in 0..5 {
        for step in 0..configs.len() {
            let which = (round + step) % configs.len();
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().to_str().unwrap().to_string();
            with_conn(&repo, |conn| {
                for index in configs[which].1 {
                    conn.execute_batch(&format!("DROP INDEX {index}"))
                        .map_err(|e| LedgerError::new("t", e.to_string()))?;
                }
                Ok(())
            })
            .unwrap();
            let started = Instant::now();
            for n in 0..rows {
                append(Draft {
                    repo_path: repo.clone(),
                    worktree_path: Some(format!("/w/{}", n % 5)),
                    session_id: Some(format!("S{}", n % 4)),
                    task_id: (n % 2 == 0).then(|| format!("T{}", n % 7)),
                    action: format!("session.{}", ["command", "stop", "start"][n % 3]),
                    object: Some(format!("echo {n}")),
                    actor_kind: Some(ActorKind::Agent),
                    outcome: Some(Outcome::Ok),
                    ..Draft::default()
                })
                .unwrap();
            }
            best[which] = best[which].min(started.elapsed());
        }
    }
    let base = best[0].as_secs_f64();
    for (index, (name, _)) in configs.iter().enumerate() {
        println!(
            "APPENDBY {name}: {:?} ({:?}/append), ratio {:.3}",
            best[index],
            best[index] / u32::try_from(rows).unwrap(),
            best[index].as_secs_f64() / base
        );
    }
}

#[test]
fn usage_events_query_uses_composite_index_and_falls_back_when_absent() {
    let (_dir, repo) = repo_dir();
    fill(&repo, 2_000);
    with_conn(&repo, |conn| {
        let plan =
            explain_usage_events_query(conn, "2026-01-01T00:00:00", "2026-02-01T00:00:00", 500_000);
        let text = plan.join(" | ");
        assert!(
            text.contains("idx_events_action_ts"),
            "expected idx_events_action_ts in query plan: {text}"
        );
        assert!(
            plan.iter()
                .all(|step| !step.starts_with("SCAN") && !step.contains("TEMP B-TREE")),
            "usage query must not full-scan events or build a temp B-tree: {text}"
        );
        // Dropping the composite index simulates a read-only open on an older
        // ledger that has not yet run a writable open; query must still succeed.
        conn.execute_batch("DROP INDEX idx_events_action_ts;")
            .map_err(|e| LedgerError::new("t", e.to_string()))?;
        let fallback_plan =
            explain_usage_events_query(conn, "2026-01-01T00:00:00", "2026-02-01T00:00:00", 500_000);
        assert!(
            !fallback_plan.is_empty(),
            "fallback query plan should succeed without idx_events_action_ts"
        );
        Ok(())
    })
    .unwrap();

    // Read-only streaming call works even without idx_events_action_ts.
    let mut visited = 0usize;
    let res = visit_readonly_usage_events(
        &repo,
        "2026-01-01T00:00:00",
        "2026-02-01T00:00:00",
        500_000,
        |_| visited += 1,
    )
    .unwrap();
    assert_eq!(res, Some(0));
    assert_eq!(visited, 0);
}

#[test]
fn visit_readonly_usage_events_handles_uninitialised_empty_and_foreign_repo() {
    // 1. Uninitialised repository returns Ok(None).
    let (_uninit_dir, uninit_repo) = repo_dir();
    let res = visit_readonly_usage_events(
        &uninit_repo,
        "2026-01-01T00:00:00",
        "2026-02-01T00:00:00",
        100,
        |_| panic!("visitor must not be called for uninitialised ledger"),
    )
    .unwrap();
    assert_eq!(res, None);

    // 2. Existing SQLite file without an `events` table returns Ok(None).
    let (_empty_dir, empty_repo) = repo_dir();
    let db_path = ledger_path(&empty_repo);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    drop(Connection::open(&db_path).unwrap());
    let res = visit_readonly_usage_events(
        &empty_repo,
        "2026-01-01T00:00:00",
        "2026-02-01T00:00:00",
        100,
        |_| panic!("visitor must not be called when events table is missing"),
    )
    .unwrap();
    assert_eq!(res, None);

    // 3. Row attributed to a foreign repository returns repository_mismatch.
    let (_foreign_dir, foreign_repo) = repo_dir();
    with_conn(&foreign_repo, |conn| {
        conn.execute(
            "INSERT INTO events (ulid, ts_utc, repo_path, actor_kind, action, outcome, detail_json)
             VALUES ('01F00000000000000000000001', '2026-01-15T00:00:00.000Z', '/some/other/repo', 'agent', 'session.usage', 'ok', '{}')",
            [],
        )
        .map_err(|e| LedgerError::new("t", e.to_string()))?;
        Ok(())
    })
    .unwrap();
    let err = visit_readonly_usage_events(
        &foreign_repo,
        "2026-01-01T00:00:00",
        "2026-02-01T00:00:00",
        100,
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err.code, "repository_mismatch");
}

#[path = "adversarial_tests.rs"]
mod adversarial;
