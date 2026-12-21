// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Interleaved A/B benchmark for:
//! 1. Queue verification concurrency: holding `WorkbenchState` store mutex across
//!    `terminal_launch::checkout` vs releasing it before checkout.
//! 2. Read-only SQLite pooling: 100 read-only workbench polls (`verifications.board`,
//!    `items.lineage`, `verifications.status`) + 100 Keep-Awake ticks
//!    (`active_workbench_runs_present`), uncached vs pooled/cached.
//! 3. Transcript FTS5 caching & deferred checkpoints: repeated `search_repo_provenance`
//!    and multi-batch `index_docs`, uncached + per-batch `TRUNCATE` vs cached + periodic
//!    `PASSIVE`.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench sqlite_contention_ab -- --smoke`

mod common;

use common::fixture::trust_repo;
use common::{interleave, Case, Report, Sample};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::Instant;
use waylode_lib::ledger::transcript_fts::{
    self, fts_db_path, fts_metrics_snapshot, search_repo_provenance, ProvenanceDoc,
    TranscriptFtsStore,
};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::sysload::{
    bench_active_workbench_runs_cached, bench_active_workbench_runs_uncached,
    bench_trim_idle_workbench_runs_cache, bench_workbench_runs_open_count,
};
use waylode_lib::workbench::WorkbenchState;

const ROUNDS: usize = 5;
const POLL_ITERS: usize = 100;
const FTS_BATCHES: usize = 20;
const FTS_SEARCHES: usize = 20;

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
    std::fs::create_dir_all(dir).expect("create repo dir");
    git_in(dir, &["init", "-b", "main"]);
    git_in(dir, &["config", "user.email", "bench@example.com"]);
    git_in(dir, &["config", "user.name", "Bench"]);
    std::fs::write(dir.join("README.md"), "bench\n").expect("write readme");
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "-m", "init"]);
    trust_repo(dir);
}

fn seed_workbench(profile: &Path, repo: &Path) -> WorkbenchState {
    let state = WorkbenchState::bench_for_profile(profile);
    state
        .bench_request(
            "repositories.put",
            &json!({
                "id": "repo-bench",
                "request_id": "req-repo-bench",
                "expected_revision": 0,
                "name": "repo-bench",
                "identity_key": format!("local:{}", repo.display()),
            })
            .to_string(),
        )
        .expect("register repo");
    state
        .bench_request(
            "items.put",
            &json!({
                "id": "task-bench",
                "request_id": "req-task-bench",
                "expected_revision": 0,
                "title": "Benchmark task",
                "repository_ids": ["repo-bench"],
                "primary_repository_id": "repo-bench",
            })
            .to_string(),
        )
        .expect("create task");
    state
}

fn bench_queue_mutex_ab(held_across_checkout: bool) -> Sample {
    let dir = tempfile::tempdir().expect("tempdir");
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
        if held_across_checkout {
            bg_state
                .bench_hold_store_during_checkout(&bg_repo)
                .expect("baseline checkout");
        } else {
            bg_state
                .bench_release_store_before_checkout(&bg_repo)
                .expect("fixed checkout");
        }
    });

    barrier.wait();
    // Give the checkout thread a tiny head start so it enters `with_store` first.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let t0 = Instant::now();
    state
        .bench_with_store_noop()
        .expect("concurrent store read");
    let concurrent_latency = t0.elapsed();
    handle.join().expect("join checkout thread");

    Sample::default()
        .counter("checkouts", 1)
        .metric(
            "concurrent_ipc_ms",
            concurrent_latency.as_secs_f64() * 1_000.0,
        )
        .elapsed(concurrent_latency)
}

fn bench_readonly_polls_ab(pooled: bool) -> Sample {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let profile = dir.path().join("workbench.sqlite");
    let state = seed_workbench(&profile, &repo);

    let board_in = json!({ "ids": ["task-bench"] }).to_string();
    let lineage_in = json!({ "ids": ["task-bench"] }).to_string();
    let status_in = json!({ "id": "task-bench" }).to_string();

    let opens_before = state.readonly_open_count();
    let t0 = Instant::now();
    for i in 0..POLL_ITERS {
        let (method, input) = match i % 3 {
            0 => ("verifications.board", board_in.as_str()),
            1 => ("items.lineage", lineage_in.as_str()),
            _ => ("verifications.status", status_in.as_str()),
        };
        if pooled {
            state.bench_request(method, input).expect("pooled poll");
        } else {
            state
                .bench_readonly_poll_uncached(method, input)
                .expect("uncached poll");
        }
    }
    let elapsed = t0.elapsed();
    let opens = if pooled {
        state.readonly_open_count() - opens_before
    } else {
        POLL_ITERS as u64
    };
    let _ = state.bench_trim_idle();

    Sample::default()
        .counter("polls", POLL_ITERS as u64)
        .counter("sqlite_opens", opens)
        .elapsed(elapsed)
}

fn bench_sampler_ticks_ab(cached: bool) -> Sample {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("workbench.sqlite");
    {
        let conn = rusqlite::Connection::open(&db).expect("open db");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE work_runs (id TEXT PRIMARY KEY, state TEXT NOT NULL, expires_at INTEGER NOT NULL);",
        )
        .expect("init work_runs");
    }
    let _ = bench_trim_idle_workbench_runs_cache();
    let opens_before = bench_workbench_runs_open_count();
    let t0 = Instant::now();
    for _ in 0..POLL_ITERS {
        let active = if cached {
            bench_active_workbench_runs_cached(&db)
        } else {
            bench_active_workbench_runs_uncached(&db)
        };
        assert!(!active);
    }
    let elapsed = t0.elapsed();
    let opens = if cached {
        bench_workbench_runs_open_count() - opens_before
    } else {
        POLL_ITERS as u64
    };
    let _ = bench_trim_idle_workbench_runs_cache();

    Sample::default()
        .counter("ticks", POLL_ITERS as u64)
        .counter("sqlite_opens", opens)
        .elapsed(elapsed)
}

fn bench_fts_ab(optimized: bool) -> Sample {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("canonical");
    let repo_str = repo.to_string_lossy().into_owned();
    let db = fts_db_path(&repo_str);

    let before = fts_metrics_snapshot();
    let t0 = Instant::now();
    if optimized {
        // Fixed path: cached handle for searches + periodic PASSIVE checkpoints on index_docs.
        let mut store = TranscriptFtsStore::open(&db).expect("open fts");
        for i in 0..FTS_BATCHES {
            store
                .index_docs(&[ProvenanceDoc {
                    doc_id: format!("opt-{i}"),
                    source_kind: "transcript".into(),
                    session_id: "sess-ab".into(),
                    file_path: Some(format!("src/file_{i}.rs")),
                    timestamp: format!("2026-12-20T00:00:{i:02}.000Z"),
                    body: format!("provenance event {i} touching file_{i}.rs"),
                }])
                .expect("index_docs");
        }
        drop(store);
        for _ in 0..FTS_SEARCHES {
            let hits = search_repo_provenance(&repo_str, "file_19.rs", 10).expect("search");
            assert_eq!(hits.len(), 1);
        }
    } else {
        // Baseline path: per-batch TRUNCATE checkpoint + fresh open/DDL per search.
        let mut store = TranscriptFtsStore::open(&db).expect("open fts");
        for i in 0..FTS_BATCHES {
            store
                .index_docs(&[ProvenanceDoc {
                    doc_id: format!("base-{i}"),
                    source_kind: "transcript".into(),
                    session_id: "sess-ab".into(),
                    file_path: Some(format!("src/file_{i}.rs")),
                    timestamp: format!("2026-12-20T00:00:{i:02}.000Z"),
                    body: format!("provenance event {i} touching file_{i}.rs"),
                }])
                .expect("index_docs");
            let _ = store.checkpoint_wal_truncated();
        }
        drop(store);
        for _ in 0..FTS_SEARCHES {
            let fresh = TranscriptFtsStore::open(&db).expect("reopen fts");
            let hits = fresh.search("file_19.rs", 10).expect("search");
            assert_eq!(hits.len(), 1);
        }
    }
    let elapsed = t0.elapsed();
    let after = fts_metrics_snapshot();
    let _ = transcript_fts::bench_trim_idle();

    Sample::default()
        .counter("batches", FTS_BATCHES as u64)
        .counter("searches", FTS_SEARCHES as u64)
        .counter("ddl_runs", after.ddl_runs - before.ddl_runs)
        .counter(
            "truncate_checkpoints",
            after.truncate_checkpoints - before.truncate_checkpoints,
        )
        .counter(
            "passive_checkpoints",
            after.passive_checkpoints - before.passive_checkpoints,
        )
        .elapsed(elapsed)
}

fn main() {
    let mut report = Report::new("sqlite_contention_ab");
    report.note(
        "Interleaved A/B comparison for queue mutex release, read-only SQLite pooling (workbench + Keep-Awake sampler), and TranscriptFtsStore caching with deferred PASSIVE checkpoints.",
    );

    let rounds = report.opts.samples(ROUNDS);
    let warmup = report.opts.warmup(1);

    // Measure host timer/scheduling noise floor with an interleaved null A/A pair.
    let null_dir = tempfile::tempdir().expect("tempdir");
    let null_repo = null_dir.path().join("repo");
    init_git_repo(&null_repo);
    let null_profile = null_dir.path().join("workbench.sqlite");
    let null_state = seed_workbench(&null_profile, &null_repo);
    let null_rows = interleave(
        vec![
            Case::new("noise_floor_null_a", || {
                let t0 = Instant::now();
                null_state.bench_with_store_noop().expect("null a");
                Sample::default().elapsed(t0.elapsed())
            }),
            Case::new("noise_floor_null_b", || {
                let t0 = Instant::now();
                null_state.bench_with_store_noop().expect("null b");
                Sample::default().elapsed(t0.elapsed())
            }),
        ],
        rounds,
        warmup,
    );
    let noise_floor_ns = null_rows[0]
        .min()
        .as_nanos()
        .abs_diff(null_rows[1].min().as_nanos()) as f64;
    report.note(format!("null A/A noise_floor_ns={noise_floor_ns:.0}"));
    eprintln!("[noise_floor] null A/A min delta = {noise_floor_ns:.0} ns");

    let rows = interleave(
        vec![
            Case::new("queue_mutex_baseline_held", || bench_queue_mutex_ab(true)),
            Case::new("queue_mutex_fixed_released", || bench_queue_mutex_ab(false)),
            Case::new("workbench_polls_baseline_uncached", || {
                bench_readonly_polls_ab(false)
            }),
            Case::new("workbench_polls_fixed_pooled", || {
                bench_readonly_polls_ab(true)
            }),
            Case::new("sampler_ticks_baseline_uncached", || {
                bench_sampler_ticks_ab(false)
            }),
            Case::new("sampler_ticks_fixed_cached", || {
                bench_sampler_ticks_ab(true)
            }),
            Case::new("fts_baseline_reopen_truncate", || bench_fts_ab(false)),
            Case::new("fts_fixed_cached_passive", || bench_fts_ab(true)),
        ],
        rounds,
        warmup,
    );

    for [base, fixed] in rows.as_chunks::<2>().0 {
        let base_min = base.min().as_secs_f64() * 1_000.0;
        let base_p95 = base.p95().as_secs_f64() * 1_000.0;
        let base_max = base.max().as_secs_f64() * 1_000.0;
        let fixed_min = fixed.min().as_secs_f64() * 1_000.0;
        let fixed_p95 = fixed.p95().as_secs_f64() * 1_000.0;
        let fixed_max = fixed.max().as_secs_f64() * 1_000.0;
        let speedup = base_min / fixed_min.max(1e-9);
        eprintln!(
            "[A/B] {} -> {}: min {base_min:.3}ms (p95 {base_p95:.3}ms, spread {:.3}ms) -> {fixed_min:.3}ms (p95 {fixed_p95:.3}ms, spread {:.3}ms) ({speedup:.2}x), counters {:?} -> {:?}",
            base.name,
            fixed.name,
            base_max - base_min,
            fixed_max - fixed_min,
            base.counters,
            fixed.counters
        );
    }

    report.extend(null_rows);
    report.extend(rows);
    report.finish();
}
