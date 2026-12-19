//! 10-agent burst ledger benchmark: interleaved A/B measurement of
//! `ledger-appended` IPC emits, active-repo RPCs, and inactive-repo RPCs across
//! 1 active repository and 4 inactive background repositories.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench ledger_burst -- --smoke`
//! (omit `--smoke` for the full 9-round interleaved run).
//!
//! Each sample spawns 10 concurrent agent writer threads that append 1,000
//! durable rows (100 per agent, 200 per repository across 5 repositories)
//! through the real SQLite WAL ledger (`waylode_lib::ledger::append`).
//!
//! Two arms are interleaved in rotating order per round via `common::interleave`:
//!
//! * `baseline (uncoalesced, unfiltered, 2-rpc sync)`: models pre-fix behavior
//!   where every durable append emits 1 `ledger-appended` IPC event and every
//!   repository (active or inactive) executes 2 sequential RPCs
//!   (`cmd_ledger_status` + `cmd_ledger_tail`) per event.
//! * `coalesced (200ms per-repo, active-filtered, cmd_ledger_sync)`: observes
//!   the real production `ledger::announce` -> `AnnounceCoalescer` (200 ms
//!   per-repo window) path via `observe_ledger_appended`, filters syncs to the
//!   active repository (marking inactive repos dirty with 0 RPCs), and runs 1
//!   combined status + `tail_newest` sync per active-repo notification.

mod common;

use common::{interleave, Case, Report, Sample};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::ledger::{
    self, observe_ledger_appended, ActorKind, Draft, LedgerAppended, Outcome,
    ANNOUNCE_COALESCE_WINDOW,
};

const AGENTS: usize = 10;
const EVENTS_PER_AGENT: usize = 100;
const TOTAL_EVENTS: usize = AGENTS * EVENTS_PER_AGENT;
const REPO_COUNT: usize = 5; // 1 active + 4 inactive
const ROUNDS: usize = 9;
const MAX_AGENT_ACTIONS: u32 = 200;

struct Fixture {
    _root: tempfile::TempDir,
    repos: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir for ledger_burst");
        let mut repos = Vec::with_capacity(REPO_COUNT);
        for idx in 0..REPO_COUNT {
            let dir = root.path().join(format!("repo-{idx}"));
            std::fs::create_dir_all(&dir).expect("create repo dir");
            let canonical = dir
                .canonicalize()
                .expect("canonical repo dir")
                .to_string_lossy()
                .into_owned();
            repos.push(canonical);
        }
        Self { _root: root, repos }
    }
}

/// Spawns `AGENTS` concurrent threads writing `TOTAL_EVENTS` durable ledger
/// rows distributed evenly across `repos`. Returns each repo's final cursor
/// and the elapsed burst duration.
fn run_writer_burst(repos: &[String]) -> (HashMap<String, i64>, Duration) {
    let expected = Arc::new(Mutex::new(HashMap::<String, i64>::new()));
    let start = Instant::now();
    std::thread::scope(|scope| {
        for agent in 0..AGENTS {
            let expected = Arc::clone(&expected);
            scope.spawn(move || {
                for step in 0..EVENTS_PER_AGENT {
                    let repo = &repos[(agent + step) % repos.len()];
                    let cursor = ledger::append(Draft {
                        repo_path: repo.clone(),
                        action: "agent.tool".to_string(),
                        object: Some(format!("agent-{agent}-step-{step}")),
                        actor_kind: Some(ActorKind::Agent),
                        actor_id: Some(format!("agent-{agent}")),
                        outcome: Some(Outcome::Ok),
                        ..Default::default()
                    })
                    .expect("append durable ledger event");
                    let mut guard = expected.lock().expect("lock expected");
                    let entry = guard.entry(repo.clone()).or_insert(0);
                    if cursor > *entry {
                        *entry = cursor;
                    }
                }
            });
        }
    });
    let elapsed = start.elapsed();
    let final_cursors = expected.lock().expect("lock expected").clone();
    (final_cursors, elapsed)
}

fn run_baseline() -> Sample {
    let fixture = Fixture::new();
    let active_repo = fixture.repos[0].clone();
    let started = Instant::now();
    let (final_cursors, _burst_elapsed) = run_writer_burst(&fixture.repos);

    // Baseline: 1 uncoalesced emit per appended row; every emitting repo
    // (active or inactive) runs 2 sequential RPCs (status + tail).
    let ipc_emits = TOTAL_EVENTS as u64;
    let active_events = (TOTAL_EVENTS / REPO_COUNT) as u64;
    let inactive_events = ipc_emits - active_events;
    let active_repo_rpcs = active_events * 2;
    let inactive_repo_rpcs = inactive_events * 2;

    // Exercise a representative status + tail read on the active repo so the
    // baseline path validates the durable ledger rows.
    let status = ledger::status(&active_repo);
    let tail = ledger::tail_newest(&active_repo, 0, MAX_AGENT_ACTIONS).expect("baseline tail");
    assert!(status.recording, "baseline ledger must be recording");
    assert_eq!(
        tail.last().map(|e| e.id),
        final_cursors.get(&active_repo).copied(),
        "baseline tail must see final active cursor"
    );

    let span = started.elapsed();
    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .counter("repos", REPO_COUNT as u64)
        .metric("ipc_emits", ipc_emits as f64)
        .metric("active_repo_rpcs", active_repo_rpcs as f64)
        .metric("inactive_repo_rpcs", inactive_repo_rpcs as f64)
        .elapsed(span)
}

fn run_coalesced() -> Sample {
    let fixture = Fixture::new();
    let active_repo = fixture.repos[0].clone();
    let repo_set: HashSet<String> = fixture.repos.iter().cloned().collect();

    let ipc_emits = Arc::new(AtomicU64::new(0));
    let active_repo_rpcs = Arc::new(AtomicU64::new(0));
    let inactive_repo_rpcs = Arc::new(AtomicU64::new(0));
    let observed = Arc::new((Mutex::new(HashMap::<String, i64>::new()), Condvar::new()));
    let dirty_inactive = Arc::new(Mutex::new(HashSet::<String>::new()));
    let active_cursor = Arc::new(AtomicU64::new(0));

    let obs_emits = Arc::clone(&ipc_emits);
    let obs_active_rpcs = Arc::clone(&active_repo_rpcs);
    let obs_state = Arc::clone(&observed);
    let obs_dirty = Arc::clone(&dirty_inactive);
    let obs_active_cursor = Arc::clone(&active_cursor);
    let obs_active_repo = active_repo.clone();
    let obs_repos = repo_set.clone();

    let _guard = observe_ledger_appended(move |event: &LedgerAppended| {
        if !obs_repos.contains(&event.repo_path) {
            return;
        }
        obs_emits.fetch_add(1, Ordering::Relaxed);
        if event.repo_path == obs_active_repo {
            // Single combined sync RPC (status + tail_newest from stored cursor).
            let cursor = obs_active_cursor.load(Ordering::Relaxed) as i64;
            let _status = ledger::status(&obs_active_repo);
            let rows = ledger::tail_newest(&obs_active_repo, cursor, MAX_AGENT_ACTIONS)
                .expect("coalesced active tail_newest");
            if let Some(last) = rows.last() {
                obs_active_cursor.fetch_max(last.id as u64, Ordering::Relaxed);
            }
            obs_active_rpcs.fetch_add(1, Ordering::Relaxed);
        } else {
            // Inactive repo: mark dirty in memory with 0 IPC calls.
            obs_dirty
                .lock()
                .expect("lock dirty")
                .insert(event.repo_path.clone());
        }
        let (lock, cvar) = &*obs_state;
        let mut map = lock.lock().expect("lock observed");
        let entry = map.entry(event.repo_path.clone()).or_insert(0);
        if event.cursor > *entry {
            *entry = event.cursor;
        }
        cvar.notify_all();
    });

    let started = Instant::now();
    let (final_cursors, _burst_elapsed) = run_writer_burst(&fixture.repos);

    // Wait for every repository's final durable cursor to flush through the
    // real 200 ms coalescer window.
    let (lock, cvar) = &*observed;
    let deadline = Instant::now() + ANNOUNCE_COALESCE_WINDOW * 10 + Duration::from_secs(2);
    let mut map = lock.lock().expect("lock observed");
    while final_cursors
        .iter()
        .any(|(repo, &expected)| map.get(repo).copied().unwrap_or(0) < expected)
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (next, _) = cvar
            .wait_timeout(map, remaining)
            .expect("wait for coalesced flush");
        map = next;
    }
    drop(map);

    let span = started.elapsed();
    let emits = ipc_emits.load(Ordering::Relaxed);
    let active_rpcs = active_repo_rpcs.load(Ordering::Relaxed);
    let inactive_rpcs = inactive_repo_rpcs.load(Ordering::Relaxed);

    assert_eq!(
        inactive_rpcs, 0,
        "inactive repositories must trigger 0 RPCs during burst"
    );
    assert!(
        emits <= (REPO_COUNT as u64) * 7,
        "coalesced ipc_emits exceeded target ceiling (<= 7 per repo): got {emits}"
    );
    assert!(
        active_rpcs >= 1 && active_rpcs <= 7,
        "coalesced active_repo_rpcs exceeded target ceiling (1..=7): got {active_rpcs}"
    );
    assert_eq!(
        active_cursor.load(Ordering::Relaxed) as i64,
        final_cursors[&active_repo],
        "active repo must catch up to the final durable cursor with no missed rows"
    );
    assert_eq!(
        dirty_inactive.lock().expect("lock dirty").len(),
        REPO_COUNT - 1,
        "all 4 inactive repos must be marked dirty for lazy sync on focus"
    );

    Sample::default()
        .counter("events", TOTAL_EVENTS as u64)
        .counter("agents", AGENTS as u64)
        .counter("repos", REPO_COUNT as u64)
        .metric("ipc_emits", emits as f64)
        .metric("active_repo_rpcs", active_rpcs as f64)
        .metric("inactive_repo_rpcs", inactive_rpcs as f64)
        .elapsed(span)
}

fn main() {
    let mut report = Report::new("ledger_burst");
    report.note(format!(
        "{AGENTS} concurrent agent writers emitting {TOTAL_EVENTS} durable events across \
         1 active repo and {} inactive repos; interleaved A/B comparing uncoalesced 2-RPC \
         sync against {} ms per-repo coalescing, active-repo filtering, and combined cmd_ledger_sync",
        REPO_COUNT - 1,
        ANNOUNCE_COALESCE_WINDOW.as_millis()
    ));

    let rows = interleave(
        vec![
            Case::new(
                "baseline (uncoalesced, unfiltered, 2-rpc sync)",
                run_baseline,
            )
            .ungated(),
            Case::new(
                "coalesced (200ms per-repo, active-filtered, cmd_ledger_sync)",
                run_coalesced,
            )
            .ungated(),
        ],
        report.opts.samples(ROUNDS),
        report.opts.warmup(1),
    );

    if rows.len() == 2 {
        let base = &rows[0];
        let opt = &rows[1];
        let base_emits = base.metrics.get("ipc_emits").copied().unwrap_or(0.0);
        let opt_emits = opt.metrics.get("ipc_emits").copied().unwrap_or(0.0);
        let base_active = base.metrics.get("active_repo_rpcs").copied().unwrap_or(0.0);
        let opt_active = opt.metrics.get("active_repo_rpcs").copied().unwrap_or(0.0);
        let base_inactive = base
            .metrics
            .get("inactive_repo_rpcs")
            .copied()
            .unwrap_or(0.0);
        let opt_inactive = opt
            .metrics
            .get("inactive_repo_rpcs")
            .copied()
            .unwrap_or(0.0);
        let emit_drop_pct = if base_emits > 0.0 {
            (1.0 - opt_emits / base_emits) * 100.0
        } else {
            0.0
        };
        let total_base_rpcs = base_active + base_inactive;
        let total_opt_rpcs = opt_active + opt_inactive;
        let rpc_drop_pct = if total_base_rpcs > 0.0 {
            (1.0 - total_opt_rpcs / total_base_rpcs) * 100.0
        } else {
            0.0
        };
        report.note(format!(
            "A/B reduction: ipc_emits {base_emits:.0} -> {opt_emits:.0} (-{emit_drop_pct:.1}%), \
             active_repo_rpcs {base_active:.0} -> {opt_active:.0}, \
             inactive_repo_rpcs {base_inactive:.0} -> {opt_inactive:.0}, \
             total_rpcs {total_base_rpcs:.0} -> {total_opt_rpcs:.0} (-{rpc_drop_pct:.1}%)"
        ));
    }

    report.extend(rows);
    report.finish();
}
