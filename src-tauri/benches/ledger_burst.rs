// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 10-agent burst ledger benchmark: interleaved A/B comparison of direct
//! single-row synchronous WAL appends vs sharded group-commit WAL write
//! batching, plus an isolated single-append latency check.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench ledger_burst -- --smoke`

mod common;

use common::{interleave, percentile, Case, Report, Sample};
use std::sync::{Arc, Barrier};
use std::time::Instant;
use waylode_lib::ledger::{self, ActorKind, Draft, Outcome};

const AGENTS: usize = 10;
const EVENTS_PER_AGENT: usize = 100;
const TOTAL_EVENTS: usize = AGENTS * EVENTS_PER_AGENT;
const ISOLATED_EVENTS: usize = 25;
const ROUNDS: usize = 5;

fn make_draft(repo: &str, agent: usize, seq: usize) -> Draft {
    Draft {
        repo_path: repo.to_string(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some(format!("agent-{agent}")),
        action: "git.commit".into(),
        object: Some(format!("agent-{agent}-seq-{seq}")),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    }
}

/// Runs the baseline (direct synchronous single-row commits).
fn run_baseline() -> Sample {
    ledger::disable_write_batching();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_string_lossy().into_owned();
    // Pre-open the database so cold schema DDL is excluded from the burst.
    ledger::append(make_draft(&repo, 0, 999_999)).expect("warmup append");
    ledger::flush_announcements();

    let before_repo = ledger::repo_metrics(&repo);
    let before_global = ledger::metrics_snapshot();
    let barrier = Arc::new(Barrier::new(AGENTS));
    let started = Instant::now();

    let mut handles = Vec::with_capacity(AGENTS);
    for agent in 0..AGENTS {
        let repo_clone = repo.clone();
        let barrier_clone = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let mut latencies_ns = Vec::with_capacity(EVENTS_PER_AGENT);
            barrier_clone.wait();
            for seq in 0..EVENTS_PER_AGENT {
                let t0 = Instant::now();
                ledger::append(make_draft(&repo_clone, agent, seq)).expect("direct append");
                latencies_ns.push(t0.elapsed().as_nanos() as u64);
            }
            latencies_ns
        }));
    }

    let mut all_latencies = Vec::with_capacity(TOTAL_EVENTS);
    for h in handles {
        all_latencies.extend(h.join().expect("agent thread"));
    }
    let span = started.elapsed();
    ledger::flush_announcements();
    let after_repo = ledger::repo_metrics(&repo);
    let after_global = ledger::metrics_snapshot();

    all_latencies.sort_unstable();
    let p95_ns = percentile(&all_latencies, 0.95);
    let wal_txs = after_repo.wal_transactions - before_repo.wal_transactions;
    let inode_stats = after_repo.inode_stats - before_repo.inode_stats;
    let ipc_emits = after_global.ipc_emits - before_global.ipc_emits;

    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .metric("wal_transactions", wal_txs as f64)
        .metric("inode_stats", inode_stats as f64)
        .metric("ipc_emits", ipc_emits as f64)
        .metric("events_per_sec", TOTAL_EVENTS as f64 / span.as_secs_f64())
        .metric("p95_append_ms", p95_ns as f64 / 1_000_000.0)
        .elapsed(span)
}

/// Runs the batched path (apples-to-apples synchronous `ledger::append()`
/// routed through the shared bounded-pool group-commit flusher).
fn run_batched() -> Sample {
    ledger::enable_write_batching();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_string_lossy().into_owned();
    // Pre-open the database so cold schema DDL is excluded from the burst.
    ledger::append(make_draft(&repo, 0, 999_999)).expect("warmup append");
    ledger::flush(&repo);
    ledger::flush_announcements();

    let before_repo = ledger::repo_metrics(&repo);
    let before_global = ledger::metrics_snapshot();
    let barrier = Arc::new(Barrier::new(AGENTS));
    let started = Instant::now();

    let mut handles = Vec::with_capacity(AGENTS);
    for agent in 0..AGENTS {
        let repo_clone = repo.clone();
        let barrier_clone = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let mut latencies_ns = Vec::with_capacity(EVENTS_PER_AGENT);
            barrier_clone.wait();
            for seq in 0..EVENTS_PER_AGENT {
                let t0 = Instant::now();
                ledger::append(make_draft(&repo_clone, agent, seq)).expect("batched append");
                latencies_ns.push(t0.elapsed().as_nanos() as u64);
            }
            latencies_ns
        }));
    }

    let mut all_latencies = Vec::with_capacity(TOTAL_EVENTS);
    for h in handles {
        all_latencies.extend(h.join().expect("agent thread"));
    }
    ledger::flush(&repo);
    let span = started.elapsed();
    ledger::flush_announcements();

    let after_repo = ledger::repo_metrics(&repo);
    let after_global = ledger::metrics_snapshot();

    all_latencies.sort_unstable();
    let p95_ns = percentile(&all_latencies, 0.95);
    let wal_txs = after_repo.wal_transactions - before_repo.wal_transactions;
    let inode_stats = after_repo.inode_stats - before_repo.inode_stats;
    let ipc_emits = after_global.ipc_emits - before_global.ipc_emits;

    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .metric("wal_transactions", wal_txs as f64)
        .metric("inode_stats", inode_stats as f64)
        .metric("ipc_emits", ipc_emits as f64)
        .metric("events_per_sec", TOTAL_EVENTS as f64 / span.as_secs_f64())
        .metric("p95_append_ms", p95_ns as f64 / 1_000_000.0)
        .elapsed(span)
}

/// Measures isolated single-writer `ledger::append()` latency with write
/// batching enabled to verify immediate first-item group commit (no 30 ms stall).
fn run_isolated_batched() -> Sample {
    ledger::enable_write_batching();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_string_lossy().into_owned();
    // Warm up SQLite schema and WAL file.
    ledger::append(make_draft(&repo, 0, 999_999)).expect("warmup append");
    ledger::flush(&repo);
    ledger::flush_announcements();

    let before_repo = ledger::repo_metrics(&repo);
    let before_global = ledger::metrics_snapshot();
    let mut latencies_ns = Vec::with_capacity(ISOLATED_EVENTS);
    let started = Instant::now();

    for seq in 0..ISOLATED_EVENTS {
        let t0 = Instant::now();
        ledger::append(make_draft(&repo, 0, seq)).expect("isolated append");
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
    }

    let span = started.elapsed();
    ledger::flush_announcements();
    let after_repo = ledger::repo_metrics(&repo);
    let after_global = ledger::metrics_snapshot();

    latencies_ns.sort_unstable();
    let p95_ns = percentile(&latencies_ns, 0.95);
    let wal_txs = after_repo.wal_transactions - before_repo.wal_transactions;
    let ipc_emits = after_global.ipc_emits - before_global.ipc_emits;

    Sample::default()
        .counter("events", ISOLATED_EVENTS as u64)
        .counter("agents", 1)
        .metric("wal_transactions", wal_txs as f64)
        .metric("ipc_emits", ipc_emits as f64)
        .metric("p95_append_ms", p95_ns as f64 / 1_000_000.0)
        .elapsed(span)
}

fn main() {
    let mut report = Report::new("ledger_burst");
    report.note(format!(
        "{AGENTS} concurrent agents x {EVENTS_PER_AGENT} events ({TOTAL_EVENTS} total): \
         interleaved A/B comparison of direct single-row synchronous ledger::append() vs \
         sharded group-commit ledger::append(), plus isolated single-append latency"
    ));

    let rows = interleave(
        vec![
            Case::new("baseline_direct_sync", run_baseline),
            Case::new("batched_sync_wal", run_batched),
            Case::new("isolated_single_append_batched", run_isolated_batched),
        ],
        report.opts.samples(ROUNDS),
        report.opts.warmup(1),
    );

    let baseline = &rows[0];
    let batched = &rows[1];
    let isolated = &rows[2];

    let base_wal = baseline.metrics["wal_transactions"];
    let batch_wal = batched.metrics["wal_transactions"];
    let base_stat = baseline.metrics["inode_stats"];
    let batch_stat = batched.metrics["inode_stats"];
    let base_ipc = baseline.metrics["ipc_emits"];
    let batch_ipc = batched.metrics["ipc_emits"];
    let isolated_p95_ms = isolated.metrics["p95_append_ms"];
    // Each agent blocks on its own append, so a group commit carries at most
    // one append per agent: ten per commit (100 commits) at best, and one per
    // commit (1000) when batching stops coalescing. How many agents are
    // already waiting when the flusher starts a commit depends on how the
    // host schedules the ten agents and the one flusher that serves this
    // repository, so it moves from round to round: rounds of unchanged code
    // ran 174-295 WAL commits on CI and local runners, and the median fell on
    // both sides of 250. Gate on the best round, as this harness gates times
    // on min-of-N, and require three appends per commit there: every round
    // on record meets it, and a batcher that stopped coalescing, or only ever
    // paired appends, cannot. The median gets a looser bound, 2.5 appends
    // per commit, so a batcher that loses part of its grouping in most
    // rounds still fails; the worst median on record is 259.
    let best_wal = batched.metric_ranges["wal_transactions"].0;
    let best_stat = batched.metric_ranges["inode_stats"].0;
    let base_min_eps = TOTAL_EVENTS as f64 / baseline.min().as_secs_f64();
    let batch_min_eps = TOTAL_EVENTS as f64 / batched.min().as_secs_f64();
    let speedup = batch_min_eps / base_min_eps;

    eprintln!(
        "\n[ledger_burst A/B summary]\n  \
         WAL transactions: {base_wal:.0} -> {batch_wal:.0} ({:.1}% reduction)\n  \
         inode stats:      {base_stat:.0} -> {batch_stat:.0} ({:.1}% reduction)\n  \
         IPC emits:        {base_ipc:.0} -> {batch_ipc:.0} (measured)\n  \
         isolated p95:     {isolated_p95_ms:.3} ms\n  \
         min-of-N rate:    {base_min_eps:.0} -> {batch_min_eps:.0} events/s ({speedup:.2}x)",
        (1.0 - batch_wal / base_wal) * 100.0,
        (1.0 - batch_stat / base_stat) * 100.0,
    );

    report.extend(rows);
    report.finish();

    assert!(
        best_wal <= base_wal / 3.0,
        "expected >= 3 appends per WAL commit in the best round of a 10-agent sync burst: baseline={base_wal}, batched best={best_wal} (median {batch_wal})"
    );
    assert!(
        best_stat <= base_stat / 3.0,
        "expected >= 3 appends per inode stat in the best round of a 10-agent sync burst: baseline={base_stat}, batched best={best_stat} (median {batch_stat})"
    );
    assert!(
        batch_wal <= base_wal / 2.5,
        "expected >= 2.5 appends per WAL commit at the median of a 10-agent sync burst: baseline={base_wal}, batched median={batch_wal} (best {best_wal})"
    );
    assert!(
        batch_ipc <= (TOTAL_EVENTS as f64) * 0.10,
        "expected >= 90% IPC emit coalescing vs 1-per-event: events={TOTAL_EVENTS}, ipc_emits={batch_ipc}"
    );
    assert!(
        isolated_p95_ms < 10.0,
        "expected isolated batched append p95 < 10 ms (no 30 ms BATCH_WINDOW stall), got {isolated_p95_ms:.3} ms"
    );
}
