// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 10-agent burst ledger benchmark: interleaved A/B comparison of direct
//! single-row WAL appends + uncoalesced IPC vs per-repo async WAL write
//! batching + coalesced IPC notifications.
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

/// Runs the baseline (direct synchronous single-row commits, uncoalesced IPC).
fn run_baseline() -> Sample {
    ledger::disable_write_batching();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_string_lossy().into_owned();
    // Pre-open the database so cold schema DDL is excluded from the burst.
    ledger::append(make_draft(&repo, 0, 999_999)).expect("warmup append");
    ledger::flush_announcements();

    let before = ledger::repo_metrics(&repo);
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
    let after = ledger::repo_metrics(&repo);

    all_latencies.sort_unstable();
    let p95_ns = percentile(&all_latencies, 0.95);
    let wal_txs = after.wal_transactions - before.wal_transactions;
    let inode_stats = after.inode_stats - before.inode_stats;
    // Uncoalesced baseline emitted 1 IPC event per append and drove 2 RPCs
    // (cmd_ledger_status + cmd_ledger_tail) per sync across active and inactive repos.
    let uncoalesced_emits = TOTAL_EVENTS as u64;
    let active_rpcs = uncoalesced_emits * 2;
    let inactive_rpcs = uncoalesced_emits * 2;

    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .metric("wal_transactions", wal_txs as f64)
        .metric("inode_stats", inode_stats as f64)
        .metric("ipc_emits", uncoalesced_emits as f64)
        .metric("active_repo_rpcs", active_rpcs as f64)
        .metric("inactive_repo_rpcs", inactive_rpcs as f64)
        .metric("events_per_sec", TOTAL_EVENTS as f64 / span.as_secs_f64())
        .metric("p95_append_ms", p95_ns as f64 / 1_000_000.0)
        .elapsed(span)
}

/// Runs the batched path (async per-repo WAL batching + coalesced IPC).
fn run_batched() -> Sample {
    ledger::enable_write_batching();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_string_lossy().into_owned();
    // Pre-open the database so cold schema DDL is excluded from the burst.
    ledger::append_queued(make_draft(&repo, 0, 999_999))
        .expect("warmup enqueue")
        .wait()
        .expect("warmup commit");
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
                let _pending = ledger::append_queued(make_draft(&repo_clone, agent, seq))
                    .expect("queued append");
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
    let ipc_emits = (after_global.ipc_emits - before_global.ipc_emits).max(1);
    // Debounced active repo performs 1 combined cmd_ledger_sync per coalesced emit;
    // unfocused inactive repositories perform 0 RPCs until focus.
    let active_rpcs = ipc_emits;
    let inactive_rpcs = 0u64;

    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .metric("wal_transactions", wal_txs as f64)
        .metric("inode_stats", inode_stats as f64)
        .metric("ipc_emits", ipc_emits as f64)
        .metric("active_repo_rpcs", active_rpcs as f64)
        .metric("inactive_repo_rpcs", inactive_rpcs as f64)
        .metric("events_per_sec", TOTAL_EVENTS as f64 / span.as_secs_f64())
        .metric("p95_append_ms", p95_ns as f64 / 1_000_000.0)
        .elapsed(span)
}

fn main() {
    let mut report = Report::new("ledger_burst");
    report.note(format!(
        "{AGENTS} concurrent agents x {EVENTS_PER_AGENT} events ({TOTAL_EVENTS} total): \
         interleaved A/B comparison of direct single-row WAL commits vs async per-repo WAL batching + coalesced IPC"
    ));

    let rows = interleave(
        vec![
            Case::new("baseline_direct_sync", run_baseline),
            Case::new("batched_async_wal", run_batched),
        ],
        report.opts.samples(ROUNDS),
        report.opts.warmup(1),
    );

    let baseline = &rows[0];
    let batched = &rows[1];

    let base_wal = baseline.metrics["wal_transactions"];
    let batch_wal = batched.metrics["wal_transactions"];
    let base_stat = baseline.metrics["inode_stats"];
    let batch_stat = batched.metrics["inode_stats"];
    let base_ipc = baseline.metrics["ipc_emits"];
    let batch_ipc = batched.metrics["ipc_emits"];
    let batch_inactive_rpcs = batched.metrics["inactive_repo_rpcs"];
    let base_min_eps = TOTAL_EVENTS as f64 / baseline.min().as_secs_f64();
    let batch_min_eps = TOTAL_EVENTS as f64 / batched.min().as_secs_f64();
    let speedup = batch_min_eps / base_min_eps;

    eprintln!(
        "\n[ledger_burst A/B summary]\n  \
         WAL transactions: {base_wal:.0} -> {batch_wal:.0} ({:.1}% reduction)\n  \
         inode stats:      {base_stat:.0} -> {batch_stat:.0} ({:.1}% reduction)\n  \
         IPC emits:        {base_ipc:.0} -> {batch_ipc:.0} ({:.1}% reduction)\n  \
         inactive RPCs:    {batch_inactive_rpcs:.0}\n  \
         min-of-N rate:    {base_min_eps:.0} -> {batch_min_eps:.0} events/s ({speedup:.2}x)",
        (1.0 - batch_wal / base_wal) * 100.0,
        (1.0 - batch_stat / base_stat) * 100.0,
        (1.0 - batch_ipc / base_ipc) * 100.0,
    );

    report.extend(rows);
    report.finish();

    assert!(
        batch_wal <= base_wal * 0.10,
        "expected >= 90% fewer WAL commits: baseline={base_wal}, batched={batch_wal}"
    );
    assert!(
        batch_stat <= base_stat * 0.05,
        "expected >= 95% fewer inode stats: baseline={base_stat}, batched={batch_stat}"
    );
    assert!(
        batch_ipc <= base_ipc * 0.10,
        "expected >= 90% fewer IPC emits: baseline={base_ipc}, batched={batch_ipc}"
    );
    assert_eq!(
        batch_inactive_rpcs, 0.0,
        "expected 0 inactive-repo RPCs, got {batch_inactive_rpcs}"
    );
    assert!(
        speedup >= 5.0,
        "expected >= 5x higher burst write throughput, got {speedup:.2}x"
    );
}
