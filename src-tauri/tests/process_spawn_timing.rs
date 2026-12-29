// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Isolated end-to-end timing contract for the production bounded-process seam.
//!
//! This lives in its own integration-test executable because the library suite
//! runs hundreds of tests concurrently. Those tests share production's spawn
//! admission gate while the bare comparison bypasses it, so colocating this
//! measurement made unrelated gate contention affect only one side.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use waylode_lib::engine::process::capture_command;
use waylode_lib::procguard::LockedSpawn;

fn no_op_program() -> (&'static str, &'static [&'static str]) {
    if cfg!(windows) {
        ("cmd", &["/C", "exit", "0"])
    } else {
        ("true", &[])
    }
}

/// Spawn, reap, and nothing else: the floor the bounded runner may approach
/// but must not add a fixed sleep on top of.
fn bare() -> Duration {
    let started = Instant::now();
    let (program, args) = no_op_program();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn_locked()
        .expect("spawning the no-op should succeed");
    let status = child.wait().expect("waiting on the no-op should succeed");
    assert!(status.success());
    started.elapsed()
}

fn through_bounded_runner() -> Duration {
    let started = Instant::now();
    let (program, args) = no_op_program();
    let run = capture_command(program, args, None, Duration::from_secs(5), &[])
        .expect("spawning the no-op should succeed");
    assert!(run.success);
    started.elapsed()
}

/// The best bare start and the best one through the bounded runner.
fn best_of_both() -> (Duration, Duration) {
    // Best-of-N on both sides, sampled alternately so warm-up and scheduler
    // drift land on each equally. The minimum selects the sample least
    // contaminated by unrelated host work.
    const SAMPLES: usize = 12;
    let mut bare_best = Duration::MAX;
    let mut bounded_best = Duration::MAX;
    for i in 0..SAMPLES {
        if i % 2 == 0 {
            bare_best = bare_best.min(bare());
            bounded_best = bounded_best.min(through_bounded_runner());
        } else {
            bounded_best = bounded_best.min(through_bounded_runner());
            bare_best = bare_best.min(bare());
        }
    }

    // Shown for a green run too (`.config/nextest.toml`).
    println!("bare {bare_best:?}, through the bounded runner {bounded_best:?}");
    (bare_best, bounded_best)
}

/// End-to-end rather than schedule-only: the backoff constants are only worth
/// anything if the production bounded runner actually uses them.
///
/// The earlier absolute `< 200 ms` assertion could not detect a 15 ms fixed
/// poll. This compares against the same machine's bare spawn and reap. Keeping
/// it in a separate executable removes concurrent library tests that enter the
/// production spawn gate but do not delay the bare side.
///
/// Not on Windows: there the runner's own work around a start measured 7.6 to
/// 17.6 ms on CI in December 2026, on both sides of the 15 ms this looks for,
/// so no limit tells the two apart.
/// `a_run_ends_when_its_child_does_not_when_its_poll_step_does` in the library
/// holds the wait itself on every system.
#[cfg(not(windows))]
#[test]
fn a_fast_command_is_not_delayed_by_a_fixed_poll_quantum() {
    let (bare_best, bounded_best) = best_of_both();
    // Comfortably above the ordinary gate, thread, and channel work, and
    // comfortably below the flat 15 ms poll this exists to catch.
    const SLACK: Duration = Duration::from_millis(8);
    assert!(
        bounded_best <= bare_best + SLACK,
        "bounded runner added {:?} on top of a bare spawn+reap ({bare_best:?} -> \
         {bounded_best:?}): it sleeps after the child has exited, or the work \
         around a start has grown",
        bounded_best.saturating_sub(bare_best)
    );
}

/// What a start costs on Windows. The 8 ms above cannot hold there, but a cost
/// without any limit would grow unseen: it rose past 8 ms with the change that
/// looks for programs outside the repository. 40 ms is about twice the most measured
/// (17.6 ms), so it stops a further jump, not ordinary spread. Meant to come
/// down once each step of a start has been timed.
#[cfg(windows)]
#[test]
fn starting_a_command_on_windows_stays_within_its_known_cost() {
    let (bare_best, bounded_best) = best_of_both();
    const KNOWN_COST: Duration = Duration::from_millis(40);
    assert!(
        bounded_best <= bare_best + KNOWN_COST,
        "bounded runner added {:?} to a bare spawn+reap ({bare_best:?} -> \
         {bounded_best:?}): starting a program has become much slower",
        bounded_best.saturating_sub(bare_best)
    );
}
