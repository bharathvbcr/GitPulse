//! A hidden session's reader sits on what it has gathered for up to
//! `HIDDEN_MAX_HOLD`. A tab that is shown meanwhile must not wait that out.
use super::{init_test_repo, recording, wait_until};
use crate::terminal::*;
use std::time::{Duration, Instant};

/// Milliseconds from showing the tab to its tail reaching the view, for one
/// session whose output (`ping`) has been gathered under the hidden hold.
fn show_latency_ms() -> u128 {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let go = dir.path().join("go");
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, log) = recording();
    let script = format!(
        "while [ ! -e '{}' ]; do sleep 0.01; done; printf ping; exec cat",
        go.display()
    );
    let spawned = spawn_session_inner(
        app.handle(),
        &state,
        dir.path().to_str().unwrap(),
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        view,
        None,
    )
    .unwrap();
    let hidden = |id: &str| {
        state
            .test_engine
            .lock_sessions()
            .get(id)
            .unwrap()
            .hidden
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    set_background_sessions(&state, std::slice::from_ref(&spawned.id));
    assert!(wait_until(Duration::from_secs(2), || hidden(&spawned.id)));
    std::fs::write(&go, b"").unwrap();
    // Long enough for the child to print and the reader to be holding the
    // output, inside the 250 ms hold with 150 ms to spare.
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        log.lock().unwrap().is_empty(),
        "a hidden session sent its output at once"
    );
    let shown = Instant::now();
    set_background_sessions(&state, &[]);
    let delivered = wait_until(Duration::from_secs(2), || !log.lock().unwrap().is_empty());
    let latency = shown.elapsed().as_millis();
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(delivered, "the tail was never sent");
    latency
}

/// The defect: `set_background_sessions` only stores a flag, and a reader
/// parked in its hidden hold was not woken by it, so a tab shown 90 ms into
/// the hold waited the remaining ~160 ms for its tail. With the hold waited
/// out in 40 ms slices that is at most one slice and a poll. Timing under host load is
/// a spread, so the median of several runs is what is asserted, against a
/// bound the old behaviour (~160 ms) is well past.
#[test]
fn a_hidden_session_shown_during_its_hold_is_sent_its_tail_within_a_frame_or_two() {
    let mut runs: Vec<u128> = (0..7).map(|_| show_latency_ms()).collect();
    runs.sort_unstable();
    println!("show latency ms, sorted: {runs:?}");
    let median = runs[runs.len() / 2];
    assert!(median < 80, "median {median} ms of {runs:?}");
}

/// The defect: a hidden reader waiting out its hold in 16 ms slices woke ~15
/// times for one burst, and none of those laps were counted in `wakeups`, the
/// counter the idle-wakeup guard reads. The laps are counted now and there are
/// few: a 250 ms hold in 40 ms slices is about seven, so the bounds below are
/// below what 16 ms slices would make (about sixteen) and above what the old,
/// uncounted code showed (the burst's own wakeup or two).
#[test]
fn a_hidden_session_holding_a_burst_wakes_a_bounded_number_of_times_and_counts_each() {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let go = dir.path().join("go");
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, log) = recording();
    let script = format!(
        "while [ ! -e '{}' ]; do sleep 0.01; done; printf ping; exec cat",
        go.display()
    );
    let spawned = spawn_session_inner(
        app.handle(),
        &state,
        dir.path().to_str().unwrap(),
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        view,
        None,
    )
    .unwrap();
    let hidden = |id: &str| {
        state
            .test_engine
            .lock_sessions()
            .get(id)
            .unwrap()
            .hidden
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    set_background_sessions(&state, std::slice::from_ref(&spawned.id));
    // The flag reaches the host by a send nobody waits on: wait for it, or a
    // burst written before it lands is sent at once with no hidden laps.
    assert!(wait_until(Duration::from_secs(2), || hidden(&spawned.id)));
    std::thread::sleep(Duration::from_millis(100));
    let before = reader_wakeups(&state, &spawned.id).unwrap();
    std::fs::write(&go, b"").unwrap();
    // Past the 250 ms hold and the send that ends it.
    assert!(
        wait_until(Duration::from_secs(5), || !log.lock().unwrap().is_empty()),
        "the burst was never sent"
    );
    std::thread::sleep(Duration::from_millis(100));
    let laps = reader_wakeups(&state, &spawned.id).unwrap() - before;
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    println!("hidden hold wakeups: {laps}");
    assert!(
        (4..=12).contains(&laps),
        "{laps} wakeups for one held burst"
    );
}

/// Ten idle sessions cost their readers nothing: each waits on the kernel
/// (a `kqueue`/`epoll` with a five-minute safety net), so the total over a
/// window of idleness does not grow with the number of sessions.
#[test]
fn ten_idle_sessions_wake_their_readers_at_most_once_between_them() {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let ids: Vec<String> = (0..10)
        .map(|_| {
            let (view, _log) = recording();
            spawn_session_inner(
                app.handle(),
                &state,
                dir.path().to_str().unwrap(),
                None,
                24,
                80,
                Some("/bin/sh".into()),
                Some(vec!["-c".into(), "echo ready; exec cat".into()]),
                None,
                view,
                None,
            )
            .unwrap()
            .id
        })
        .collect();
    std::thread::sleep(Duration::from_millis(700));
    let total = |state: &TerminalSessions| -> u64 {
        ids.iter()
            .map(|id| reader_wakeups(state, id).unwrap())
            .sum()
    };
    let before = total(&state);
    std::thread::sleep(Duration::from_millis(1500));
    let woke = total(&state) - before;
    for id in &ids {
        let _ = kill_session(&state, id, KillOrigin::Unspecified);
    }
    println!("ten idle sessions: {woke} reader wakeups in 1.5 s");
    assert!(woke <= 1, "ten idle readers woke {woke} times in 1.5 s");
}
