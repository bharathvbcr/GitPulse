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

/// On the primary screen, reattaching at the PTY's current size after an
/// earlier resize must skip the `cols - 1 -> cols` nudge so shells do not
/// repaint duplicate prompts.
#[test]
fn a_primary_screen_attach_after_an_earlier_resize_at_unchanged_size_does_not_make_the_program_redraw(
) {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    // The resize's own SIGWINCH, printed by the program before the detach.
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let replayed = seen(&shown).matches("winch").count();
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown).matches("winch").count();
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert_eq!(
        after, replayed,
        "primary-screen attach at unchanged size sent SIGWINCH"
    );
}

/// On the alternate screen (full-screen TUI), bytes drawn at 80 columns before
/// a resize to 100 mean the replayed stream is mixed-geometry, so reattaching
/// at 100 columns must still send SIGWINCH to trigger a clean TUI redraw.
#[test]
fn an_alternate_screen_attach_after_the_pty_was_resized_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "printf '\\033[?1049h';");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    // The resize's own SIGWINCH, printed by the program before the detach.
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    // The same size the PTY has now: only its history says it was once other.
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let replayed = seen(&shown).matches("winch").count();
    let redrew = wait_until(Duration::from_secs(10), || {
        seen(&shown).matches("winch").count() > replayed
    });
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        redrew,
        "no SIGWINCH reached the alternate-screen program after the attach"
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

/// On the primary screen, wrapping the in-memory ring at an unchanged geometry
/// must NOT trigger a SIGWINCH resize nudge.
#[test]
fn a_primary_screen_attach_after_the_ring_wrapped_at_unchanged_size_does_not_make_the_program_redraw(
) {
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
    assert!(
        replayed >= RING_BYTES,
        "a full ring was replayed: {replayed}"
    );
    acknowledge_output(&state, &spawned.id, replayed).unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "primary-screen attach after ring wrap sent SIGWINCH"
    );
}

/// On the alternate screen (full-screen TUI), once the durable transcript is
/// clipped past the attach replay cap (`DEFAULT_ATTACH_REPLAY_BYTES`), the
/// replay is not the full screen, so the TUI must receive SIGWINCH to redraw
/// cleanly even at an unchanged size.
#[test]
fn an_alternate_screen_attach_after_the_ring_wrapped_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let gate = tempfile::tempdir().unwrap();
    let up_file = gate.path().join("up");
    let go_file = gate.path().join("go");
    let script = format!(
        "touch '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; printf '\\033[?1049h'; head -c 4500000 /dev/zero | tr '\\0' a;",
        up_file.display(),
        go_file.display()
    );
    let (_dir, spawned, _first) = spawn_at_24x80(&state, &script);
    assert!(wait_until(Duration::from_secs(10), || up_file.exists()));
    // Detach before printing >4 MiB so the reader drains at full speed without
    // stalling on the unacknowledged first view's 512 KiB window.
    assert!(detach_session(&state, &spawned.id).unwrap());
    std::fs::write(&go_file, b"").unwrap();
    let past_attach_cap = DEFAULT_ATTACH_REPLAY_BYTES as u64 + 100_000;
    assert!(
        wait_until(Duration::from_secs(20), || ring_written(
            &state,
            &spawned.id
        ) >= past_attach_cap),
        "the session printed {} bytes",
        ring_written(&state, &spawned.id)
    );
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 24, 80, second).unwrap();
    let replayed: usize = shown.lock().unwrap().iter().map(Vec::len).sum();
    assert!(
        replayed >= DEFAULT_ATTACH_REPLAY_BYTES,
        "expected clipped 4 MiB replay, got {replayed}"
    );
    acknowledge_output(&state, &spawned.id, replayed).unwrap();
    let redrew = wait_until(Duration::from_secs(10), || seen(&shown).contains("winch"));
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(redrew, "no SIGWINCH reached the alternate-screen program");
}

/// The decision, without a PTY: primary-screen attaches at unchanged geometry
/// skip the nudge; alternate-screen attaches skip only when the replay is whole
/// at unchanged geometry; a resume after shedding never skips.
#[test]
fn only_a_whole_replay_at_an_unchanged_size_makes_a_nudge_redundant() {
    let target = bounded_pty_size(24, 80);
    let same = Some((24, 80));
    let primary_whole = Nudge::Attach {
        replay_is_whole: true,
        alternate_screen: false,
    };
    let primary_partial = Nudge::Attach {
        replay_is_whole: false,
        alternate_screen: false,
    };
    let alt_whole = Nudge::Attach {
        replay_is_whole: true,
        alternate_screen: true,
    };
    let alt_partial = Nudge::Attach {
        replay_is_whole: false,
        alternate_screen: true,
    };
    assert!(primary_whole.is_redundant(same, target));
    assert!(primary_partial.is_redundant(same, target));
    assert!(alt_whole.is_redundant(same, target));
    assert!(!alt_partial.is_redundant(same, target));
    assert!(
        !primary_whole.is_redundant(Some((24, 81)), target),
        "columns differ"
    );
    assert!(
        !primary_whole.is_redundant(Some((25, 80)), target),
        "rows differ"
    );
    assert!(!primary_whole.is_redundant(None, target), "size unknown");
    assert!(!Nudge::Resume.is_redundant(same, target));
    assert_eq!(
        (primary_whole.cause(), Nudge::Resume.cause()),
        ("attach", "resume")
    );
}
