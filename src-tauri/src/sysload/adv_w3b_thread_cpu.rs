// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Adversary tests for lane W3b item 2: can the CPU-bounded tests pass
//! vacuously on a host that has the clock, and is `cpu_since` right?
// Every test here is gated to the hosts that have the thread CPU clock, so the
// imports carry the same gate (elsewhere they would be unused).
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::{clock_or_skip, cpu_since, try_thread_cpu};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::{Duration, Instant};

/// A skip taken on a host that has the clock would turn four timing tests into
/// silent passes. macOS and Linux have the clock, so on them the reading must
/// be there, on the test thread and on a fresh thread.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn held_the_clock_is_there_on_macos_and_linux_for_every_thread() {
    assert!(try_thread_cpu().is_some());
    assert!(clock_or_skip("adv", try_thread_cpu()).is_some());
    let fresh = std::thread::scope(|scope| {
        scope
            .spawn(|| clock_or_skip("adv", try_thread_cpu()))
            .join()
            .unwrap()
    });
    assert!(fresh.is_some(), "a fresh thread has no clock reading");
}

/// The reading is CPU, not wall: a sleeping thread spends none, a spinning one
/// spends about what it ran. A clock that silently read wall time would make
/// every bound loose on a loaded host and tight on an idle one.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn held_the_reading_is_cpu_time_not_wall_time() {
    let Some(start) = clock_or_skip(
        "held_the_reading_is_cpu_time_not_wall_time",
        try_thread_cpu(),
    ) else {
        return;
    };
    std::thread::sleep(Duration::from_millis(300));
    let slept = cpu_since(start);
    assert!(
        slept < Duration::from_millis(100),
        "a sleeping thread used {slept:?} of CPU"
    );
    // Spin until the clock under test has charged this thread a fixed amount,
    // however long that takes on the wall. A spin of a fixed wall time was
    // charged whatever share of a core the host gave it: 29 ms of 120 ms in a
    // parallel suite on a four-core runner, which read as a broken clock. The
    // wall limit only ends a spin on a clock that never advances.
    let want = Duration::from_millis(60);
    let give_up = crate::test_support::coverage_relaxed(Duration::from_secs(10));
    let wall = Instant::now();
    let mut x = 0u64;
    while cpu_since(start) - slept < want && wall.elapsed() < give_up {
        x = std::hint::black_box(x.wrapping_add(1));
    }
    let waited = wall.elapsed();
    let spun = cpu_since(start) - slept;
    assert!(
        spun >= want,
        "a spinning thread used only {spun:?} of CPU in {waited:?} ({x})"
    );
    // One thread is never charged more CPU than the wall time it had. The
    // allowance is for the two clocks being read a moment apart.
    let most = waited + Duration::from_millis(20);
    assert!(
        spun <= most,
        "a thread that ran for {waited:?} was charged {spun:?} of CPU"
    );
}
