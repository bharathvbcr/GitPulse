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
use waylode_lib::watcher::bench_seam::{CommonDirFanoutBench, StormClassifier};

const EVENTS: usize = 10_000;
const IGNORED_PREFIXES: usize = 600;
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

fn main() {
    let mut report = Report::new("watcher");
    let worktree = tempfile::tempdir().expect("temp dir");
    let root = worktree.path();
    let git_dir = root.join(".git");
    std::fs::create_dir_all(git_dir.join("refs/heads")).expect("git dir");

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

    let fanout = CommonDirFanoutBench::new(&git_dir, FANOUT_WORKTREES, FANOUT_ACTIVE_TABS);
    let ref_events = ref_fanout_burst(&git_dir);

    report.note(format!(
        "{EVENTS} generated events against {kept} ignored-directory prefixes (IgnoreRules populated); \
         CommonDirHub fan-out over {FANOUT_WORKTREES} worktrees ({FANOUT_ACTIVE_TABS} active tabs) and {} ref events",
        ref_events.len()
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

    let rows = interleave(
        vec![classifier_case, fanout_case],
        report.opts.samples(60),
        report.opts.warmup(5),
    );
    report.extend(rows);
    report.finish();
}
