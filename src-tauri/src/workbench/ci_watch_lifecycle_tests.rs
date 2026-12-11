use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[test]
fn hibernated_idle_parks_with_zero_ticks_and_wakes_on_ci_signal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    let host = WorkbenchState::for_profile(&path);
    let coordinator = Arc::new(crate::lifecycle::LifecycleCoordinator::new(false));
    coordinator.set_hibernated(true);
    let ticks = Arc::new(AtomicUsize::new(0));

    let worker_host = host.clone();
    let worker_coord = Arc::clone(&coordinator);
    let worker_ticks = Arc::clone(&ticks);
    let handle = std::thread::spawn(move || {
        drive_with_coordinator(
            &worker_host,
            &worker_coord,
            Duration::from_millis(15),
            |_watcher, _held| {
                worker_ticks.fetch_add(1, Ordering::SeqCst);
            },
        );
    });

    // Wait for the initial startup tick, then verify the hibernated idle loop
    // parks indefinitely with zero additional ticks over > 8x sweep_period.
    assert!(crate::test_support::wait_until(
        Duration::from_secs(2),
        || ticks.load(Ordering::SeqCst) >= 1,
    ));
    assert_eq!(ticks.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(140));
    assert_eq!(
        ticks.load(Ordering::SeqCst),
        1,
        "hibernated idle ci_watch must not tick periodically"
    );

    // Signaling a CI attempt-branch registration wakes the loop immediately.
    coordinator.wake_ci_watch();
    let wake_start = Instant::now();
    assert!(crate::test_support::wait_until(
        Duration::from_secs(2),
        || ticks.load(Ordering::SeqCst) >= 2,
    ));
    assert_eq!(ticks.load(Ordering::SeqCst), 2);
    assert!(
        wake_start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(500)),
        "wake_ci_watch should wake hibernated ci_watch immediately"
    );

    // Shutdown exits the loop promptly.
    coordinator.set_shutting_down();
    handle.join().unwrap();
}
