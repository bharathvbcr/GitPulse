// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration regression and parity tests for:
//! - Queue verification releasing `WorkbenchState`'s SQLite mutex before `terminal_launch::checkout`
//! - Bounded read-only `Store` pooling and atomic upgrade flag in `WorkbenchState`
//! - Cached read-only `workbench.sqlite` connection in Keep-Awake `active_workbench_runs_present`
//! - Cached `TranscriptFtsStore` handles and periodic `PASSIVE` checkpoints in `index_docs`

mod common;

use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use waylode_lib::idle_trim::run_idle_trim_core;
use waylode_lib::ledger::transcript_fts::{
    self, fts_db_path, fts_metrics_snapshot, search_repo_provenance, ProvenanceDoc,
    TranscriptFtsStore, PASSIVE_CHECKPOINT_BATCH_INTERVAL,
};
use waylode_lib::ledger::{self, ActorKind, Draft, Outcome};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::sysload::{
    bench_active_workbench_runs_cached, bench_active_workbench_runs_uncached,
    bench_trim_idle_workbench_runs_cache, bench_workbench_runs_open_count,
};
use waylode_lib::workbench::WorkbenchState;

fn git_in(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .status_locked()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

fn init_git_repo(dir: &Path) {
    common::unmetered_spawns();
    std::fs::create_dir_all(dir).expect("create repo dir");
    git_in(dir, &["init", "-b", "main"]);
    git_in(dir, &["config", "user.email", "test@example.com"]);
    git_in(dir, &["config", "user.name", "Test"]);
    std::fs::write(dir.join("README.md"), "test\n").expect("write readme");
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "-m", "init"]);
    common::trust_repo(dir);
}

fn seed_workbench(profile: &Path, repo: &Path) -> WorkbenchState {
    let state = WorkbenchState::bench_for_profile(profile);
    state
        .bench_request(
            "repositories.put",
            &json!({
                "id": "repo-int",
                "request_id": "req-repo-int",
                "expected_revision": 0,
                "name": "repo-int",
                "identity_key": format!("local:{}", repo.display()),
            })
            .to_string(),
        )
        .expect("register repo");
    state
        .bench_request(
            "items.put",
            &json!({
                "id": "task-int",
                "request_id": "req-task-int",
                "expected_revision": 0,
                "title": "Integration task",
                "repository_ids": ["repo-int"],
                "primary_repository_id": "repo-int",
            })
            .to_string(),
        )
        .expect("create task");
    state
}

#[test]
fn queue_checkout_does_not_hold_workbench_store_mutex() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let profile = dir.path().join("workbench.sqlite");
    let state = seed_workbench(&profile, &repo);
    let repo_str = repo.to_string_lossy().into_owned();

    let barrier = Arc::new(Barrier::new(2));
    let bg_state = state.clone();
    let bg_barrier = Arc::clone(&barrier);
    let bg_repo = repo_str.clone();

    let handle = std::thread::spawn(move || {
        bg_barrier.wait();
        bg_state
            .bench_release_store_before_checkout(&bg_repo)
            .expect("checkout outside mutex")
    });

    barrier.wait();
    std::thread::yield_now();
    let t0 = Instant::now();
    state
        .bench_with_store_noop()
        .expect("concurrent store read");
    let concurrent_elapsed = t0.elapsed();
    let head = handle.join().unwrap();
    assert!(head.is_some(), "expected HEAD commit oid from checkout");
    assert!(
        concurrent_elapsed < common::env::coverage_relaxed(Duration::from_millis(250)),
        "concurrent store read unexpectedly stalled for {concurrent_elapsed:?}"
    );
}

#[test]
fn workbench_readonly_polls_reuse_pool_and_match_uncached_parity() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let profile = dir.path().join("workbench.sqlite");
    let state = seed_workbench(&profile, &repo);

    let board_in = json!({ "ids": ["task-int"] }).to_string();
    let lineage_in = json!({ "ids": ["task-int"] }).to_string();
    let status_in = json!({ "id": "task-int" }).to_string();

    let opens_before = state.readonly_open_count();
    for i in 0..100 {
        let (method, input) = match i % 3 {
            0 => ("verifications.board", board_in.as_str()),
            1 => ("items.lineage", lineage_in.as_str()),
            _ => ("verifications.status", status_in.as_str()),
        };
        state.bench_request(method, input).unwrap();
    }
    let opens_delta = state.readonly_open_count() - opens_before;
    assert!(
        (1..=4).contains(&opens_delta),
        "100 read-only polls must use <= 4 pooled opens, got {opens_delta}"
    );

    for (method, input) in [
        ("verifications.board", board_in.as_str()),
        ("items.lineage", lineage_in.as_str()),
        ("verifications.status", status_in.as_str()),
    ] {
        let pooled = state.bench_request(method, input).unwrap();
        let uncached = state.bench_readonly_poll_uncached(method, input).unwrap();
        assert_eq!(pooled, uncached, "parity mismatch on {method}");
    }

    assert!(state.bench_trim_idle());
}

#[test]
fn sampler_active_workbench_runs_caches_connection_and_trims_on_idle() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("workbench.sqlite");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE work_runs (id TEXT PRIMARY KEY, state TEXT NOT NULL, expires_at INTEGER NOT NULL);",
        )
        .unwrap();
    }

    let _ = bench_trim_idle_workbench_runs_cache();
    let opens_before = bench_workbench_runs_open_count();
    for _ in 0..100 {
        assert!(!bench_active_workbench_runs_cached(&db));
    }
    assert_eq!(
        bench_workbench_runs_open_count() - opens_before,
        1,
        "100 Keep-Awake ticks must open SQLite once"
    );
    assert_eq!(
        bench_active_workbench_runs_cached(&db),
        bench_active_workbench_runs_uncached(&db)
    );

    let report = run_idle_trim_core(None);
    assert!(
        report.sqlite_trimmed >= 1,
        "run_idle_trim_core should trim the cached sampler connection"
    );
}

#[test]
fn transcript_fts_caches_handle_and_defers_truncate_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    let repo_str = repo.to_string_lossy().into_owned();
    init_git_repo(&repo);

    ledger::record(Draft {
        repo_path: repo_str.clone(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("claude".into()),
        session_id: Some("sess-int-1".into()),
        action: "file.edit".into(),
        object: Some("src/auth.rs".into()),
        outcome: Some(Outcome::Ok),
        detail_json: Some("{\"reason\":\"integration fts cache\"}".into()),
        ..Default::default()
    });

    let before_search = fts_metrics_snapshot();
    let first = search_repo_provenance(&repo_str, "auth.rs integration", 10).unwrap();
    for _ in 0..20 {
        let again = search_repo_provenance(&repo_str, "auth.rs integration", 10).unwrap();
        assert_eq!(again, first);
    }
    let after_search = fts_metrics_snapshot();
    assert_eq!(after_search.opens - before_search.opens, 1);
    assert_eq!(after_search.ddl_runs - before_search.ddl_runs, 1);

    // Multi-batch index_docs uses periodic PASSIVE checkpoints and 0 TRUNCATE checkpoints.
    let db = fts_db_path(&repo_str);
    let mut store = TranscriptFtsStore::open(&db).unwrap();
    let before_idx = fts_metrics_snapshot();
    for i in 0..20 {
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: format!("int-batch-{i}"),
                source_kind: "transcript".into(),
                session_id: "sess-int-batch".into(),
                file_path: Some(format!("src/item_{i}.rs")),
                timestamp: format!("2026-12-20T00:00:{i:02}.000Z"),
                body: format!("batch {i} payload for item_{i}.rs"),
            }])
            .unwrap();
    }
    let after_idx = fts_metrics_snapshot();
    assert_eq!(
        after_idx.truncate_checkpoints - before_idx.truncate_checkpoints,
        0
    );
    assert_eq!(
        after_idx.passive_checkpoints - before_idx.passive_checkpoints,
        (20 / PASSIVE_CHECKPOINT_BATCH_INTERVAL) as u64
    );

    assert!(transcript_fts::bench_trim_idle() >= 1);
}
