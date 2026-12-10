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

/// With `waylode-vt` server-side snapshots, a session resized from 80 to 100
/// columns prior to detach already has its screen rebuilt at 100 columns.
/// Reattaching at 100 columns delivers the authoritative snapshot and sends
/// zero `SIGWINCH` signals (and no `cols - 1` resize nudge).
#[test]
fn an_attach_after_the_pty_was_resized_does_not_make_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    // The resize's own SIGWINCH, printed by the program before the detach.
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    // Same post-resize dimensions: snapshot is authoritative, zero SIGWINCH.
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let replayed = seen(&shown).matches("winch").count();
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown).matches("winch").count();
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert_eq!(
        after, replayed,
        "reattaching at post-resize dimensions must not send SIGWINCH"
    );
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

/// With `waylode-vt` server-side snapshots, wrapping the 512 KiB raw byte ring
/// still yields an authoritative VT screen snapshot on attach, so reattaching
/// at unchanged dimensions sends zero `SIGWINCH` signals.
#[test]
fn an_attach_after_the_ring_wrapped_does_not_make_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, _first) = spawn_at_24x80(&state, "head -c 600000 /dev/zero | tr '\\0' a;");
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
    let replayed: usize = shown.lock().unwrap().iter().map(Vec::len).sum();
    assert!(replayed > 0, "snapshot was delivered");
    acknowledge_output(&state, &spawned.id, replayed).unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "wrapped ring attach must not send SIGWINCH: {after:?}"
    );
}

/// The decision, without a PTY: an attach at the size already set never
/// resizes, an attach at a different size resizes once, and a resume after
/// shedding always nudges.
#[test]
fn attach_skips_resize_at_unchanged_size_and_resume_always_nudges() {
    let target = bounded_pty_size(24, 80);
    let same = Some((24, 80));
    assert!(Nudge::Attach.is_redundant(same, target));
    assert!(
        !Nudge::Attach.is_redundant(Some((24, 81)), target),
        "columns differ"
    );
    assert!(
        !Nudge::Attach.is_redundant(Some((25, 80)), target),
        "rows differ"
    );
    assert!(!Nudge::Attach.is_redundant(None, target), "size unknown");
    assert!(!Nudge::Resume.is_redundant(same, target));
    assert_eq!(
        (Nudge::Attach.cause(), Nudge::Resume.cause()),
        ("attach", "resume")
    );
}
