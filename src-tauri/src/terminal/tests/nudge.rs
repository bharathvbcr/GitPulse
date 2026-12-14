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

fn snapshot_text(spawned: &TerminalSpawned) -> String {
    spawned
        .snapshot
        .as_ref()
        .map(|snap| {
            snap.lines
                .iter()
                .map(|row| {
                    row.runs
                        .iter()
                        .map(|run| run.text.as_str())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Same-size reattach restores the screen via the structured `waylode-vt`
/// snapshot without emitting any `SIGWINCH`.
#[test]
fn an_attach_that_replays_everything_at_an_unchanged_size_does_not_make_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    let attached = attach_session(&state, &spawned.id, 24, 80, second).unwrap();
    assert!(
        snapshot_text(&attached).contains("ready"),
        "the snapshot restores the screen"
    );
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "the program was resized: {after:?}"
    );
}

/// Positive control for the one above: the same program, attached at another
/// size, receives a single `SIGWINCH` (`master.resize(target)`).
#[test]
fn an_attach_at_another_size_still_makes_the_program_redraw() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let redrew = wait_until(Duration::from_secs(10), || seen(&shown).contains("winch"));
    std::thread::sleep(Duration::from_millis(300));
    let count = seen(&shown).matches("winch").count();
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(redrew, "no SIGWINCH reached the program");
    assert_eq!(
        count, 1,
        "changed-size attach must emit a single SIGWINCH, got {count}"
    );
}

/// With host-side `waylode-vt`, a session resized before detach already has an
/// up-to-date VT grid at the new size, so reattaching at that same size restores
/// via snapshot with zero `SIGWINCH`.
#[test]
fn an_attach_after_the_pty_was_resized_restores_via_snapshot_without_sigwinch() {
    let state = TerminalSessions::default();
    let (_dir, spawned, first) = spawn_at_24x80(&state, "");
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("ready")));
    resize_session(&state, &spawned.id, 30, 100).unwrap();
    // The resize's own SIGWINCH, printed by the program before the detach.
    assert!(wait_until(Duration::from_secs(10), || seen(&first).contains("winch")));
    assert!(detach_session(&state, &spawned.id).unwrap());
    let (second, shown) = recording();
    let attached = attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    let snap = attached.snapshot.as_ref().expect("attach returns snapshot");
    assert_eq!((snap.rows, snap.cols), (30, 100));
    assert!(snapshot_text(&attached).contains("winch"));
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "same-size attach after prior resize emitted unexpected SIGWINCH: {after:?}"
    );
}

/// A resize made before any output followed by same-size reattach restores via
/// snapshot with zero new `SIGWINCH`.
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
    let attached = attach_session(&state, &spawned.id, 30, 100, second).unwrap();
    assert!(
        snapshot_text(&attached).contains("ready"),
        "the snapshot holds the screen after the resize"
    );
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "the attach made the program redraw: {after:?}"
    );
}

/// Even after >512 KiB of output wraps the raw ring buffer, the host `waylode-vt`
/// instance still holds the canonical screen + scrollback, so same-size reattach
/// restores via snapshot without emitting `SIGWINCH`.
#[test]
fn an_attach_after_the_ring_wrapped_restores_via_snapshot_without_sigwinch() {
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
    let attached = attach_session(&state, &spawned.id, 24, 80, second).unwrap();
    let snap = attached.snapshot.as_ref().expect("attach returns snapshot");
    assert!(
        snapshot_text(&attached).contains("aaaa"),
        "snapshot should contain wrapped output"
    );
    assert_eq!((snap.rows, snap.cols), (24, 80));
    std::thread::sleep(Duration::from_millis(800));
    let after = seen(&shown);
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    assert!(
        !after.contains("winch"),
        "same-size attach after ring wrap emitted unexpected SIGWINCH: {after:?}"
    );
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
