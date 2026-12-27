// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The watcher's per-event classifier over a 10k-event burst.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench watcher`.
//!
//! `record_event_signal` decides, for every filesystem event the debounce loop
//! receives, whether it names a change worth a refresh and of what class. It
//! runs on the watch thread, so its cost per event is the ceiling on how fast a
//! storm (a `git checkout`, a build, an editor's save-all) can be drained
//! before events queue behind it.
//!
//! The burst is generated and deterministic: 10,000 modify events spread over
//! source files, build output, ignored directories, git internals and
//! generated state, classified against `IgnoreRules` populated with 600 ignored
//! directory prefixes (the shape `git ls-files -o -i --directory` returns for a
//! repository with a few dozen build trees). Work counters (admitted, dropped,
//! paths recorded) sit next to the time so a change that classifies differently
//! cannot pass as a speedup. `events_per_s` is the headline figure.
//!
//! The classifier is reached through `watcher::bench_seam`, which calls the
//! same function the watch loop calls.

mod common;

use common::{interleave, Case, Report, Sample};
use notify::event::{DataChange, ModifyKind};
use notify::{Event, EventKind};
use std::path::{Path, PathBuf};
use waylode_lib::watcher::bench_seam::{
    plan_linux_common_dir_bench, CommonDirFanoutBench, MultiplexBenchHarness, StormClassifier,
};

const EVENTS: usize = 10_000;
const IGNORED_PREFIXES: usize = 600;
const MULTIPLEX_WORKTREES: usize = 50;
const FANOUT_WORKTREES: usize = 50;
const FANOUT_ACTIVE_TABS: usize = 24;

fn modify(path: PathBuf) -> Event {
    Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any))).add_path(path)
}

/// 10k events whose mix is fixed by index, not by a random generator.
fn burst(worktree: &Path) -> Vec<Event> {
    (0..EVENTS)
        .map(|i| {
            let path = match i % 20 {
                // 60% ordinary source edits under 200 directories.
                0..=11 => worktree.join(format!("src/mod{:03}/file{i}.rs", i % 200)),
                // 15% build output.
                12..=14 => worktree.join(format!("target/debug/deps/lib{i}.rlib")),
                // 10% inside a directory the ignore rules cover.
                15 | 16 => worktree.join(format!("scratch{:03}/out/{i}.log", i % IGNORED_PREFIXES)),
                // 5% git internals, 5% generated state a refresh itself writes.
                17 => worktree
                    .join(".git")
                    .join(format!("objects/{:02x}/{i:038x}", i % 256)),
                18 => worktree.join(format!(".devcouncil/codeintel/part{}.sqlite-wal", i % 7)),
                // 5% documents, which add a second change class.
                _ => worktree.join(format!("docs/page{i}.md")),
            };
            modify(path)
        })
        .collect()
}

/// 10k events distributed across the first 10 of 50 sibling worktrees, leaving
/// 40 idle worktrees whose `PollSkip` epochs must remain vouched.
fn multiplex_burst(worktrees: &[PathBuf]) -> Vec<Event> {
    const ACTIVE_WORKTREES: usize = 10;
    (0..EVENTS)
        .map(|i| {
            let wt = &worktrees[i % ACTIVE_WORKTREES];
            let path = match i % 10 {
                0..=6 => wt.join(format!("src/mod{:02}/file{i}.rs", i % 50)),
                7 | 8 => wt.join(format!("target/debug/deps/lib{i}.rlib")),
                _ => wt.join(format!("docs/page{i}.md")),
            };
            modify(path)
        })
        .collect()
}

/// Deterministic 110-event ref burst across 50 subscribed worktrees:
/// - 50 loose branch commits (wt-01..wt-49 + wt-01)
/// - 20 rapid `packed-refs` writes
/// - 20 rapid `refs/remotes/origin/wt-01` writes
/// - 20 rapid `refs/tags/v1.0.*` writes
fn ref_fanout_burst(common_dir: &Path) -> Vec<Event> {
    let mut events = Vec::with_capacity(110);
    for i in 1..FANOUT_WORKTREES {
        events.push(modify(common_dir.join(format!("refs/heads/wt-{i:02}"))));
    }
    events.push(modify(common_dir.join("refs/heads/wt-01")));
    for _ in 0..20 {
        events.push(modify(common_dir.join("packed-refs")));
    }
    for _ in 0..20 {
        events.push(modify(common_dir.join("refs/remotes/origin/wt-01")));
    }
    for i in 0..20 {
        events.push(modify(common_dir.join(format!("refs/tags/v1.0.{i}"))));
    }
    events
}

/// Deterministic 500-event git internal noise burst across `.lock` files,
/// `objects/`, `logs/`, `worktrees/`, and unrecognized `.git/` metadata.
/// The strict allowlist must produce zero wakeups across all 50 worktrees.
fn git_noise_burst(common_dir: &Path) -> Vec<Event> {
    (0..500)
        .map(|i| {
            let path = match i % 5 {
                0 => common_dir.join(format!("refs/heads/wt-{:02}.lock", (i % 49) + 1)),
                1 => common_dir.join(format!("objects/{:02x}/{i:038x}", i % 256)),
                2 => common_dir.join(format!("logs/refs/heads/wt-{:02}", (i % 49) + 1)),
                3 => common_dir.join(format!("worktrees/wt-{:02}/index", (i % 49) + 1)),
                _ => common_dir.join(format!("tmp-internal-{i}.meta")),
            };
            modify(path)
        })
        .collect()
}

fn main() {
    let mut report = Report::new("watcher");
    let worktree = tempfile::tempdir().expect("temp dir");
    let root = worktree.path();
    let git_dir = root.join(".git");
    std::fs::create_dir_all(git_dir.join("refs/heads/team/feature")).expect("git dir");
    std::fs::create_dir_all(git_dir.join("refs/remotes/origin")).expect("git remotes");
    std::fs::create_dir_all(git_dir.join("refs/tags")).expect("git tags");
    for shard in 0..256u16 {
        std::fs::create_dir_all(git_dir.join(format!("objects/{shard:02x}")))
            .expect("git objects shard");
    }
    std::fs::create_dir_all(git_dir.join("worktrees/wt-01/logs")).expect("git worktrees");
    std::fs::create_dir_all(git_dir.join("logs/refs/heads")).expect("git logs");
    std::fs::create_dir_all(git_dir.join("hooks")).expect("git hooks");
    std::fs::create_dir_all(git_dir.join("info")).expect("git info");
    std::fs::create_dir_all(git_dir.join("modules/sub")).expect("git modules");

    let common_dir_plan = plan_linux_common_dir_bench(&git_dir, 2048);
    assert!(
        !common_dir_plan.budget_exceeded,
        "pruned Linux common_dir plan must fit well within the shared budget"
    );
    assert_eq!(
        common_dir_plan.excluded_dirs, 6,
        "objects, worktrees, logs, hooks, info, and modules must all be pruned from the refs pass"
    );
    // .git (non-recursive) and refs, refs/heads, refs/heads/team,
    // refs/heads/team/feature, refs/remotes, refs/remotes/origin, refs/tags: 8.
    // The 256 object shards, logs, hooks, info and modules take none. Linked
    // worktrees are watched after the refs, one per folder (worktrees, wt-01,
    // wt-01/logs: 3), so a worktree being added or removed reaches every
    // open checkout; linux_budget's own test counts them the same way.
    assert_eq!(
        common_dir_plan.descriptors_needed,
        8 + 3,
        "256 object shards + logs/hooks/info/modules must not consume descriptors"
    );

    // `git ls-files -o -i --directory -z` output: NUL-separated, trailing '/'.
    let ignored: String = (0..IGNORED_PREFIXES)
        .map(|n| format!("scratch{n:03}/\0"))
        .collect();
    let (classifier, kept) = StormClassifier::new(root, &git_dir, &ignored);
    assert_eq!(
        kept, IGNORED_PREFIXES,
        "the fixture's ignore list was not fully parsed"
    );
    let events = burst(root);

    let mux_parent = tempfile::tempdir().expect("mux parent");
    let mux_root = mux_parent.path().canonicalize().expect("canonical parent");
    let sibling_worktrees: Vec<PathBuf> = (0..MULTIPLEX_WORKTREES)
        .map(|i| {
            let wt = mux_root.join(format!("wt-{i:02}"));
            std::fs::create_dir_all(wt.join("src")).expect("worktree dir");
            wt
        })
        .collect();
    let mux_harness =
        MultiplexBenchHarness::new(&mux_root, &sibling_worktrees).expect("multiplex harness");
    assert_eq!(
        mux_harness.stream_count(),
        1,
        "50 sibling worktrees must multiplex onto 1 native stream"
    );
    let mux_events = multiplex_burst(&sibling_worktrees);

    let fanout = CommonDirFanoutBench::new(&git_dir, FANOUT_WORKTREES, FANOUT_ACTIVE_TABS);
    let ref_events = ref_fanout_burst(&git_dir);
    let noise_events = git_noise_burst(&git_dir);

    report.note(format!(
        "{EVENTS} generated events against {kept} ignored-directory prefixes (IgnoreRules populated); \
         {MULTIPLEX_WORKTREES}-worktree multiplexed dispatch over {} stream; \
         CommonDirHub fan-out over {FANOUT_WORKTREES} worktrees ({FANOUT_ACTIVE_TABS} active tabs), \
         {} ref events, and {} noise events; \
         Linux common_dir plan: {} descriptors ({} pruned dirs)",
        mux_harness.stream_count(),
        ref_events.len(),
        noise_events.len(),
        common_dir_plan.descriptors_needed,
        common_dir_plan.excluded_dirs
    ));

    let classifier_case = Case::new(format!("record_event_signal {EVENTS}-event burst"), || {
        let started = std::time::Instant::now();
        let outcome = classifier.classify(&events);
        let elapsed = started.elapsed();
        std::hint::black_box(&outcome);
        Sample::default()
            .counter("events", EVENTS as u64)
            .counter("admitted", outcome.admitted)
            .counter("dropped", outcome.dropped)
            .counter("paths_recorded", outcome.paths_recorded)
            .counter("kinds", outcome.kinds)
            .counter("truncated", u64::from(outcome.truncated))
            .metric("events_per_s", EVENTS as f64 / elapsed.as_secs_f64())
            .elapsed(elapsed)
    });
    let multiplex_case = Case::new(
        format!(
            "multiplex_{MULTIPLEX_WORKTREES}_worktrees_dispatch_and_vouch {EVENTS}-event burst"
        ),
        || {
            let started = std::time::Instant::now();
            let outcome = mux_harness.dispatch_and_vouch(&mux_events);
            let elapsed = started.elapsed();
            assert_eq!(outcome.streams, 1);
            assert_eq!(outcome.vouched_idle, 40);
            assert_eq!(outcome.invalidated, 10);
            std::hint::black_box(&outcome);
            Sample::default()
                .counter("worktrees", outcome.worktrees)
                .counter("streams", outcome.streams)
                .counter("events", outcome.events)
                .counter("vouched_idle", outcome.vouched_idle)
                .counter("invalidated", outcome.invalidated)
                .metric("events_per_s", EVENTS as f64 / elapsed.as_secs_f64())
                .elapsed(elapsed)
        },
    );

    let fanout_case = Case::new(
        format!("common_dir_hub {FANOUT_WORKTREES}-worktree ref fan-out burst"),
        || {
            let started = std::time::Instant::now();
            let outcome = fanout.run_burst(&ref_events, started, 1);
            let elapsed = started.elapsed();
            std::hint::black_box(&outcome);
            Sample::default()
                .counter("worktrees", FANOUT_WORKTREES as u64)
                .counter("events", ref_events.len() as u64)
                .counter("wakeups", outcome.wakeups)
                .counter("coalesced_drops", outcome.coalesced_drops)
                .counter("filtered_drops", outcome.filtered_drops)
                .metric(
                    "events_per_s",
                    ref_events.len() as f64 / elapsed.as_secs_f64(),
                )
                .elapsed(elapsed)
        },
    );

    let noise_case = Case::new(
        format!("common_dir_hub {FANOUT_WORKTREES}-worktree git noise burst"),
        || {
            let started = std::time::Instant::now();
            let outcome = fanout.run_burst(&noise_events, started, 1);
            let elapsed = started.elapsed();
            assert_eq!(
                outcome.wakeups, 0,
                "git internal noise burst must produce zero wakeups"
            );
            assert_eq!(outcome.active_tab_wakeups, 0);
            assert_eq!(outcome.parked_scan_wakeups, 0);
            std::hint::black_box(&outcome);
            Sample::default()
                .counter("worktrees", FANOUT_WORKTREES as u64)
                .counter("events", noise_events.len() as u64)
                .counter("wakeups", outcome.wakeups)
                .counter("descriptors", common_dir_plan.descriptors_needed as u64)
                .counter("excluded_dirs", common_dir_plan.excluded_dirs as u64)
                .metric(
                    "events_per_s",
                    noise_events.len() as f64 / elapsed.as_secs_f64(),
                )
                .elapsed(elapsed)
        },
    );

    let rows = interleave(
        vec![classifier_case, multiplex_case, fanout_case, noise_case],
        report.opts.samples(60),
        report.opts.warmup(5),
    );
    report.extend(rows);
    report.finish();
}
