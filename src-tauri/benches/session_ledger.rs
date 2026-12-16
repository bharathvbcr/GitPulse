//! Interleaved benchmark for `SessionLedger` WAL-mode SQLite metadata
//! resolution (`list_sessions` path) and concurrent unpinned OSC title updates
//! with live `brief()` / `is_protected()` readers at 12 and 24 sessions.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench session_ledger`
//! or `-- --smoke` for a quick check.

mod common;

use common::{interleave, Case, Report, Sample};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use waylode_lib::terminal::session_ledger::{NewSessionRow, SessionLedger, SESSION_LEDGER_DB_FILE};

const ROUNDS: usize = 9;
const WARMUP: usize = 2;
const TITLE_ROUNDS_PER_SAMPLE: usize = 4;

fn seed_ledger(sessions: usize) -> (tempfile::TempDir, Arc<SessionLedger>, Vec<String>) {
    let dir = tempfile::tempdir().expect("create bench tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create bench repo dir");
    let repo_str = repo.to_string_lossy().into_owned();
    let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
    let ledger = Arc::new(SessionLedger::open(&db_path));

    let mut ids = Vec::with_capacity(sessions);
    for idx in 0..sessions {
        let tid = format!("term-bench-{sessions}-{idx:02}");
        ledger.record_spawn(NewSessionRow {
            terminal_id: tid.clone(),
            launcher: "claude".into(),
            native_id: Some(format!("11111111-1111-4111-8111-{idx:012}")),
            repo_path: repo_str.clone(),
            start_dir: Some(repo_str.clone()),
            cwd: repo_str.clone(),
            mode: Some("default".into()),
            reopen_row_id: None,
            parent_row_id: None,
        });
        if idx % 4 == 0 {
            let _ = ledger.set_title(&tid, Some(&format!("Pinned {idx}")), true);
        } else {
            let _ = ledger.set_title(&tid, Some(&format!("Initial {idx}")), false);
        }
        if idx % 3 == 0 {
            let _ = ledger.set_protected(&tid, true);
        }
        ids.push(tid);
    }

    (dir, ledger, ids)
}

fn listing_case(sessions: usize) -> Case<'static> {
    let (_dir, ledger, ids) = seed_ledger(sessions);
    let step = AtomicU64::new(0);
    Case::new(format!("list_sessions_metadata_{sessions}"), move || {
        let _keep_dir_alive = &_dir;
        let tick = step.fetch_add(1, Ordering::Relaxed);
        let titles: Vec<String> = (0..sessions)
            .map(|i| format!("⠋ Tick {tick} session {i}"))
            .collect();
        let queries: Vec<(&str, Option<&str>)> = ids
            .iter()
            .zip(titles.iter())
            .map(|(id, title)| (id.as_str(), Some(title.as_str())))
            .collect();

        let before = ledger.stats();
        let started = Instant::now();
        let resolved = ledger.resolve_listing_metadata(&queries);
        let elapsed = started.elapsed();
        let after = ledger.stats();

        assert_eq!(resolved.len(), sessions);
        let lookups = after.batch_lookups - before.batch_lookups;
        let full_rewrites = after.full_file_rewrites - before.full_file_rewrites;
        let row_updates = after.title_updates - before.title_updates;
        assert_eq!(lookups, 1);
        assert_eq!(full_rewrites, 0);

        Sample::default()
            .counter("sessions", sessions as u64)
            .counter("batched_lookups", lookups)
            .counter("single_row_updates", row_updates)
            .counter("full_file_rewrites", full_rewrites)
            .elapsed(elapsed)
    })
}

fn concurrent_updates_case(sessions: usize) -> Case<'static> {
    let (_dir, ledger, ids) = seed_ledger(sessions);
    let step = AtomicU64::new(0);
    Case::new(
        format!("concurrent_title_updates_and_reads_{sessions}"),
        move || {
            let _keep_dir_alive = &_dir;
            let tick = step.fetch_add(1, Ordering::Relaxed);
            let before = ledger.stats();
            let started = Instant::now();

            std::thread::scope(|scope| {
                let w_ledger = Arc::clone(&ledger);
                let w_ids = &ids;
                scope.spawn(move || {
                    for round in 0..TITLE_ROUNDS_PER_SAMPLE {
                        for (idx, tid) in w_ids.iter().enumerate() {
                            let title = format!("Update {tick}-{round}-{idx}");
                            let _ = w_ledger.set_title(tid, Some(&title), false);
                        }
                    }
                });

                let r_ledger = Arc::clone(&ledger);
                let r_ids = &ids;
                scope.spawn(move || {
                    for _ in 0..TITLE_ROUNDS_PER_SAMPLE {
                        for tid in r_ids {
                            let brief = r_ledger.brief(tid).expect("bench session brief");
                            std::hint::black_box(brief.protected);
                            std::hint::black_box(r_ledger.is_protected(tid));
                        }
                    }
                });
            });

            let elapsed = started.elapsed();
            let after = ledger.stats();

            let full_rewrites = after.full_file_rewrites - before.full_file_rewrites;
            let row_updates = after.title_updates - before.title_updates;
            assert_eq!(full_rewrites, 0);

            Sample::default()
                .counter("sessions", sessions as u64)
                .counter("title_calls", (sessions * TITLE_ROUNDS_PER_SAMPLE) as u64)
                .counter("single_row_updates", row_updates)
                .counter("reads", (sessions * TITLE_ROUNDS_PER_SAMPLE * 2) as u64)
                .counter("full_file_rewrites", full_rewrites)
                .elapsed(elapsed)
        },
    )
}

fn main() {
    let mut report = Report::new("session_ledger");
    report.note(
        "WAL-mode SQLite SessionLedger: batched list_sessions metadata resolution and \
         concurrent unpinned OSC title updates vs brief()/is_protected() reads at 12 and 24 sessions",
    );
    let rows = interleave(
        vec![
            listing_case(12),
            listing_case(24),
            concurrent_updates_case(12),
            concurrent_updates_case(24),
        ],
        report.opts.samples(ROUNDS),
        report.opts.warmup(WARMUP),
    );
    report.extend(rows);
    report.finish();
}
