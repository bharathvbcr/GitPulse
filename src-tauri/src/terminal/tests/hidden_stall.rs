// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How long the reader blocks a program on a full tty for a view that is not
//! looking. A hidden session's own stall allowance is minutes long; a view
//! that has already lagged must not be given all of it again.
use super::{init_test_repo, recording, wait_until};
use crate::terminal::flow::{Route, OUTPUT_WINDOW};
use crate::terminal::*;
use std::time::Duration;

/// The defect: the reader reserved a hidden session with `reserve_unclamped`,
/// so a hidden session whose view had lagged waited the whole 120 s allowance
/// on every window it failed to acknowledge (an agent CLI in a background tab
/// of a minimised app), with the ring lock held. It is clamped to
/// `RELAPSE_STALL` like a visible view.
#[test]
fn a_hidden_session_that_lagged_sheds_after_the_relapse_stall_not_its_own_allowance() {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let go = dir.path().join("go");
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, _log) = recording();
    let script = format!(
        "while [ ! -e '{}' ]; do sleep 0.01; done; printf pong; exec cat",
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
    let flow = state
        .test_engine
        .lock_sessions()
        .get(&spawned.id)
        .unwrap()
        .flow
        .clone();
    set_background_sessions(&state, std::slice::from_ref(&spawned.id));
    assert!(wait_until(Duration::from_secs(2), || state
        .test_engine
        .lock_sessions()
        .get(&spawned.id)
        .unwrap()
        .hidden
        .load(std::sync::atomic::Ordering::Relaxed)));
    // A view that shed once and resumed, with its window full again.
    flow.reserve(OUTPUT_WINDOW, Duration::ZERO).unwrap();
    assert_eq!(
        flow.reserve(1, Duration::ZERO).unwrap(),
        Route::Shed { began: true }
    );
    flow.acknowledge(OUTPUT_WINDOW).unwrap();
    assert_eq!(
        flow.reserve(OUTPUT_WINDOW, Duration::ZERO).unwrap(),
        Route::Resume
    );
    std::fs::write(&go, b"").unwrap();
    let shed = wait_until(Duration::from_secs(8), || flow.is_shedding());
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        shed,
        "the hidden session's reader was still waiting after 8 s: it is not clamped to RELAPSE_STALL"
    );
}
