// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! When a view that takes a session over makes the program redraw by changing
//! the PTY's size (`repaint`): a program that handles `SIGWINCH` by printing
//! `winch` shows which attaches did.
use super::{init_test_repo, recording, wait_until};
use crate::terminal::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn seen(log: &Arc<Mutex<Vec<Vec<u8>>>>) -> String {
    String::from_utf8_lossy(&log.lock().unwrap().concat()).into_owned()
}

/// A session at 24x80 that prints `before`, then `winch` for each `SIGWINCH`.
fn spawn_at_24x80(
    state: &TerminalSessions,
    before: &str,
) -> (tempfile::TempDir, TerminalSpawned, Arc<Mutex<Vec<Vec<u8>>>>) {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let (view, log) = recording();
    let script =
        format!("trap 'printf winch' WINCH; {before} echo ready; while :; do sleep 0.05; done");
    let spawned = spawn_session_inner(
        app.handle(),
        state,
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

    drop(app);
    (dir, spawned, log)
}

fn ring_written(state: &TerminalSessions, id: &str) -> u64 {
    let sessions = state.test_engine.lock_sessions();
    let ring = sessions.get(id).unwrap().ring.lock().unwrap();
    ring.written()
}

/// The defect: every attach changed the size twice, so a program whose whole
/// output the new view had just been replayed (at the size it already had)
/// redrew itself over a correct screen.
#[test]
fn an_attach_that_replays_everything_at_an_unchanged_size_does_not_make_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 24, 80, second).unwrap();
    assert!(seen(&shown).contains("ready"), "the replay is shown");
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "the program was resized: {after:?}"
    );
}

/// Positive control for the one above: the same program, attached at another
/// size, does redraw, so its silence there is the skip and not a dead trap.
#[test]
fn an_attach_at_another_size_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let redrew = wait_until(Duration::from_secs(10), || seen(&shown).contains("winch"));
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(redrew, "no SIGWINCH reached the program");
}

/// The defect: nothing recorded that the PTY had changed size during the
/// session. Bytes drawn at 80 columns, a resize to 100 and a reattach at 100
/// replayed the 80-column frames at 100 columns, and the nudge was skipped as
/// "the replay is the whole output at an unchanged size", so no SIGWINCH
/// repaired the screen.
#[test]
fn an_attach_after_the_pty_was_resized_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    // The resize's own SIGWINCH, printed by the program before the detach.
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    // Counted before the attach: the program may redraw before it returns.
    let replayed = seen(&first).matches("winch").count();
    let (second, shown) = recording();
    // The same size the PTY has now: only its history says it was once other.
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let redrew = wait_until(Duration::from_secs(10), || {
        seen(&shown).matches("winch").count() > replayed
    });
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(redrew, "no SIGWINCH reached the program after the attach");
}

/// The defect: any resize ever made, even before the program printed its first
/// byte, switched the skip off for good. The first fit of a new tab changes the
/// size almost always, so the skip almost never applied. Everything the ring
/// holds was drawn at the size the PTY has now, so the replay is the screen.
#[test]
fn an_attach_after_a_resize_made_before_any_output_does_not_make_the_program_redraw() {
    let state = TerminalSessions::default();
    let go = tempfile::tempdir().unwrap();
    let go_file = go.path().join("go");
    let up_file = go.path().join("up");
    // Up (the trap is set) without a byte printed, then held until told to go.
    let wait_for_go = format!(
        "touch '{}'; while [ ! -e '{}' ]; do sleep 0.05; done;",
        up_file.display(),
        go_file.display()
    );
    let (_dir, spawned, first) = spawn_at_24x80(&state, &wait_for_go);
    assert!(wait_until(Duration::from_secs(10), || up_file.exists()));
    // The size changes while the program has printed nothing. Its own
    // `SIGWINCH` is the only output so far, and comes after the change.
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    std::fs::write(&go_file, b"").unwrap();
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let replayed = seen(&shown).matches("winch").count();
    assert_eq!(replayed, 1, "the replay holds the resize's own redraw");
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown).matches("winch").count();
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert_eq!(after, replayed, "the attach made the program redraw");
}

/// The ring is one window long: once it has dropped output the replay is not
/// the screen, and the program must redraw it even at an unchanged size.
#[test]
fn an_attach_after_the_ring_wrapped_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, _first) = spawn_at_24x80(&state, "head -c 600000 /dev/zero | tr '\\0' a;");
    // The first view acknowledges nothing, so the reader waits on its window
    // once it has sent one: past the ring's size is as far as it gets, and is
    // enough for the ring to have dropped its oldest bytes.
    let past_the_ring = RING_BYTES as u64;
    assert!(
        wait_until(Duration::from_secs(20), || ring_written(
            &state,
            &spawned.id
        ) > past_the_ring),
        "the session printed {} bytes",
        ring_written(&state, &spawned.id)
    );
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 24, 80, second).unwrap();
    // The replay filled the new view's window, as a full ring does; a view
    // acknowledges what it has painted, and without that nothing more is sent.
    let replayed: usize = shown.lock().unwrap().iter().map(Vec::len).sum();
    assert!(
        replayed >= RING_BYTES,
        "a full ring was replayed: {replayed}"
    );
    acknowledge_output(&state, &spawned.id, replayed).unwrap();
    let redrew = wait_until(Duration::from_secs(10), || seen(&shown).contains("winch"));
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(redrew, "no SIGWINCH reached the program");
}

/// The decision, without a PTY: only an attach with a whole replay at the
/// size already set may skip, and a resume after shedding never does.
#[test]
fn only_a_whole_replay_at_an_unchanged_size_makes_a_nudge_redundant() {
    let target = bounded_pty_size(24, 80);
    let same = Some((24, 80));
    let whole = Nudge::Attach {
        replay_is_whole: true,
    };
    let partial = Nudge::Attach {
        replay_is_whole: false,
    };
    assert!(whole.is_redundant(same, target));
    assert!(!partial.is_redundant(same, target));
    assert!(
        !whole.is_redundant(Some((24, 81)), target),
        "columns differ"
    );
    assert!(!whole.is_redundant(Some((25, 80)), target), "rows differ");
    assert!(!whole.is_redundant(None, target), "size unknown");
    assert!(!Nudge::Resume.is_redundant(same, target));
    assert_eq!((whole.cause(), Nudge::Resume.cause()), ("attach", "resume"));
}
