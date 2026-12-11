use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[test]
fn hibernated_idle_parks_with_zero_sweeps_and_wakes_on_review_signal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host = WorkbenchState::for_profile(&dir.path().join("workbench.sqlite"));
    let coord = Arc::new(crate::lifecycle::LifecycleCoordinator::new(false));
    coord.set_hibernated(true);
    let sweeps = Arc::new(AtomicUsize::new(0));

    let t_host = host.clone();
    let t_coord = Arc::clone(&coord);
    let t_sweeps = Arc::clone(&sweeps);
    let handle = std::thread::spawn(move || {
        drive_with_coordinator(&t_host, &t_coord, Duration::from_millis(25), |_, _| {
            t_sweeps.fetch_add(1, Ordering::AcqRel);
        });
    });

    let wait_for = |target: usize| {
        assert!(
            crate::test_support::wait_until(Duration::from_millis(500), || {
                sweeps.load(Ordering::Acquire) >= target
            }),
            "expected at least {target} sweeps within 500ms, got {}",
            sweeps.load(Ordering::Acquire)
        );
    };

    // Initial sweep runs once, then parks indefinitely while hibernated with zero in-flight work.
    wait_for(1);
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        sweeps.load(Ordering::Acquire),
        1,
        "verification_driver must not tick periodically while hibernated with no in-flight work"
    );

    // Domain wake (e.g. task moved to review) wakes immediately (< 500 ms).
    coord.wake_verification();
    wait_for(2);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sweeps.load(Ordering::Acquire), 2);

    // Workbench WAL / store write wake also wakes immediately.
    coord.wake_workbench();
    wait_for(3);

    host.shutdown();
    coord.wake_all();
    handle.join().expect("verification_driver thread joined");
}
