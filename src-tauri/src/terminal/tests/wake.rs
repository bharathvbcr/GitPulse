// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A hidden session's reader sits on what it has gathered for up to
//! `HIDDEN_MAX_HOLD`. A tab that is shown meanwhile must not wait that out.
use super::{init_test_repo, recording, wait_until};
use crate::terminal::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A view that keeps the instant each message reached it, so a latency is read
/// from the delivery itself and not from the next lap of a polling loop.
fn timed_recording() -> (OutputSink, Arc<Mutex<Vec<Instant>>>) {
    let arrivals: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let into = arrivals.clone();
    let sink = OutputSink::channel(tauri::ipc::Channel::new(move |body| {
        if let tauri::ipc::InvokeResponseBody::Raw(_) = body {
            into.lock().unwrap().push(Instant::now());
        }
        Ok(())
    }));
    (sink, arrivals)
}

/// One session whose output (`ping`) is gathered under the hidden hold and
/// then shown: how long its tail took to reach the view, and, as the same
/// run's baseline, how long a keystroke's echo then took on the same session,
/// reader and view, with no hold in the way.
struct ShowTiming {
    shown: Duration,
    echo: Duration,
}

fn show_timing() -> ShowTiming {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let go = dir.path().join("go");
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, log) = timed_recording();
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
    let laps = reader_wakeups(&state, &spawned.id).unwrap();
    std::fs::write(&go, b"").unwrap();
    // The reader counts a lap only while it holds output for a hidden tab, so
    // a new lap means `ping` is printed and held. Waiting for that, not for a
    // fixed time, keeps a child that is slow to print (a loaded runner) from
    // being read as latency in showing the tab.
    assert!(
        wait_until(Duration::from_secs(2), || {
            reader_wakeups(&state, &spawned.id).unwrap() > laps
        }),
        "the hidden reader never held the output"
    );
    assert!(
        log.lock().unwrap().is_empty(),
        "a hidden session sent its output at once"
    );
    let shown_at = Instant::now();
    set_background_sessions(&state, &[]);
    let delivered = wait_until(Duration::from_secs(2), || !log.lock().unwrap().is_empty());
    let shown = log.lock().unwrap().first().map(|at| *at - shown_at);
    // The baseline: the session is on screen now, so the terminal's echo of a
    // keystroke goes straight through the same reader to the same view.
    let before = log.lock().unwrap().len();
    let typed_at = Instant::now();
    let typed = write_to_session(&state, &spawned.id, "x");
    let echoed = wait_until(Duration::from_secs(2), || {
        log.lock().unwrap().len() > before
    });
    let echo = log.lock().unwrap().get(before).map(|at| *at - typed_at);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(delivered, "the tail was never sent");
    typed.expect("type into the shown session");
    assert!(echoed, "the keystroke was never echoed");
    ShowTiming {
        shown: shown.expect("the tail's arrival"),
        echo: echo.expect("the echo's arrival"),
    }
}

/// The defect: `set_background_sessions` only stores a flag, and a reader
/// parked in its hidden hold was not woken by it, so a tab shown 90 ms into
/// the hold waited the remaining ~160 ms for its tail. With the hold waited
/// out in 40 ms slices that is at most one slice and a poll.
///
/// What a runner adds to every delivery (scheduling the reader, the trip to
/// the view) is not the hold's to answer for, and a slow runner adds a lot of
/// it: a macOS CI runner measured a 120 ms median where a developer machine
/// measured 46 (CI run 46726506536). So each run is measured against its own
/// baseline, the echo of a keystroke on the same session once it is shown,
/// and the budget applies to what showing adds to that: under two frames at
/// 25 fps, as before. Timing under host load is a spread, so the median of
/// several runs is what is asserted, and the old behaviour (~160 ms over the
/// baseline) is well past it.
#[test]
fn a_hidden_session_shown_during_its_hold_is_sent_its_tail_within_a_frame_or_two() {
    let runs: Vec<ShowTiming> = (0..7).map(|_| show_timing()).collect();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let mut added: Vec<f64> = runs
        .iter()
        .map(|run| ms(run.shown.saturating_sub(run.echo)))
        .collect();
    added.sort_by(f64::total_cmp);
    let shown: Vec<f64> = runs.iter().map(|run| ms(run.shown)).collect();
    let echo: Vec<f64> = runs.iter().map(|run| ms(run.echo)).collect();
    println!("show ms {shown:.1?}, echo ms {echo:.1?}, added ms, sorted: {added:.1?}");
    let median = added[added.len() / 2];
    assert!(
        median < 80.0,
        "showing added a median {median:.1} ms over the echo: added {added:.1?}, shown {shown:.1?}, echo {echo:.1?}"
    );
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
