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
    // output, well inside the 250 ms hold.
    std::thread::sleep(Duration::from_millis(90));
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
/// out in 16 ms slices that is one slice and a poll. Timing under host load is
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
