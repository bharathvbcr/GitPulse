//! Popout terminal window teardown and dead-sink recovery integration tests.
//!
//! Real shells and real PTYs through the production `TerminalSessions` +
//! `gitpulse-ptyd` host stack; `MockRuntime` supplies the Tauri `AppHandle`
//! and window registry.
#![cfg(unix)]

use std::sync::{mpsc, Mutex};
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{WebviewWindowBuilder, WindowEvent};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::{
    attach_session_in_window, kill_session, list_sessions, session_ledger::SpawnHints,
    spawn_session_recorded_isolated_in_window, teardown_window_sessions, KillOrigin, OutputSink,
    TerminalSessions,
};

mod common;

static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct TerminalCleanup(TerminalSessions);
impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        if let Err(error) = waylode_lib::terminal::shutdown_sessions(&self.0) {
            eprintln!("PTY test cleanup incomplete: {error}");
        }
    }
}

fn repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir.path())
        .status_locked()
        .unwrap()
        .success());
    common::trust_repo(dir.path());
    dir
}

fn noop_sink() -> OutputSink {
    OutputSink::channel(Channel::new(|_| Ok(())))
}

fn failing_sink_with_signal() -> (OutputSink, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::sync_channel(4);
    let sink = OutputSink::channel(Channel::new(move |_| {
        let _ = tx.try_send(());
        Err(tauri::Error::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "webview channel closed",
        )))
    }));
    (sink, rx)
}

fn spawn_sleep_in_window(
    app: &tauri::AppHandle<tauri::test::MockRuntime>,
    state: &TerminalSessions,
    repo_path: &str,
    window_label: &str,
    output: OutputSink,
) -> String {
    spawn_session_recorded_isolated_in_window(
        app,
        state,
        repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), "echo ready; sleep 60".into()]),
        None,
        output,
        SpawnHints::default(),
        None,
        Some(window_label.to_owned()),
    )
    .expect("spawn shell in window")
    .id
}

fn wait_for_live_count(state: &TerminalSessions, expected: usize, timeout: Duration) {
    assert!(
        common::env::wait_until(timeout, || {
            list_sessions(state)
                .unwrap()
                .into_iter()
                .filter(|s| !s.ending)
                .count()
                == expected
        }),
        "timed out waiting for {expected} live sessions"
    );
}

#[test]
fn closing_popout_terminates_unprotected_shells_and_decreases_live_count() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    let label = "waylode-popout-terminal-1";
    let first = spawn_sleep_in_window(app.handle(), &state, repo_path, label, noop_sink());
    let second = spawn_sleep_in_window(app.handle(), &state, repo_path, label, noop_sink());
    wait_for_live_count(&state, 2, Duration::from_secs(5));

    let summary = teardown_window_sessions(&state, label);
    let mut expected_killed = vec![first, second];
    expected_killed.sort();
    assert_eq!(summary.killed, expected_killed);
    assert!(summary.detached.is_empty());

    wait_for_live_count(&state, 0, Duration::from_secs(10));
}

#[test]
fn closing_popout_kills_unprotected_and_detaches_protected_for_main_reattach() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    let label = "waylode-popout-terminal-2";
    let unprotected = spawn_sleep_in_window(app.handle(), &state, repo_path, label, noop_sink());
    let protected = spawn_sleep_in_window(app.handle(), &state, repo_path, label, noop_sink());
    assert!(state.session_ledger().set_protected(&protected, true));
    wait_for_live_count(&state, 2, Duration::from_secs(5));

    let summary = teardown_window_sessions(&state, label);
    assert_eq!(summary.killed, vec![unprotected]);
    assert_eq!(summary.detached, vec![protected.clone()]);

    wait_for_live_count(&state, 1, Duration::from_secs(10));

    // Protected session must be detached and reattachable from "main".
    let reattached =
        attach_session_in_window(&state, &protected, 24, 80, noop_sink(), Some("main".into()))
            .expect("protected session should be reattachable from main");
    assert_eq!(reattached.id, protected);

    // Clean up protected session with direct close.
    kill_session(&state, &protected, KillOrigin::TabClose).unwrap();
}

#[test]
fn closing_popout_leaves_main_and_other_popout_sessions_unaffected() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    let main_id = spawn_sleep_in_window(app.handle(), &state, repo_path, "main", noop_sink());
    let popout_a = spawn_sleep_in_window(
        app.handle(),
        &state,
        repo_path,
        "waylode-popout-terminal-1",
        noop_sink(),
    );
    let popout_b = spawn_sleep_in_window(
        app.handle(),
        &state,
        repo_path,
        "waylode-popout-terminal-2",
        noop_sink(),
    );
    wait_for_live_count(&state, 3, Duration::from_secs(5));

    // Closing popout-1 kills only popout-1.
    let summary = teardown_window_sessions(&state, "waylode-popout-terminal-1");
    assert_eq!(summary.killed, vec![popout_a]);
    assert!(summary.detached.is_empty());

    // Defensively calling teardown on "main" is a no-op.
    let main_summary = teardown_window_sessions(&state, "main");
    assert!(main_summary.killed.is_empty());
    assert!(main_summary.detached.is_empty());

    wait_for_live_count(&state, 2, Duration::from_secs(10));

    // Both surviving sessions remain viewed/attached in their own windows.
    let err_main =
        attach_session_in_window(&state, &main_id, 24, 80, noop_sink(), Some("main".into()))
            .unwrap_err();
    assert!(err_main.contains("already shown in a tab"), "{err_main}");
    let err_b =
        attach_session_in_window(&state, &popout_b, 24, 80, noop_sink(), Some("main".into()))
            .unwrap_err();
    assert!(err_b.contains("already shown in a tab"), "{err_b}");
}

#[test]
fn dead_sink_for_missing_window_detaches_session_while_live_window_stays_attached() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    let _main_window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    // 1. Failing sink whose owning window does NOT exist must auto-detach and
    //    become reattachable from "main".
    let (gone_sink, gone_rx) = failing_sink_with_signal();
    let orphaned = spawn_sleep_in_window(
        app.handle(),
        &state,
        repo_path,
        "waylode-popout-terminal-gone",
        gone_sink,
    );
    gone_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("failing sink for missing window should be invoked");

    assert!(
        common::env::wait_until(Duration::from_secs(5), || {
            attach_session_in_window(&state, &orphaned, 24, 80, noop_sink(), Some("main".into()))
                .is_ok()
        }),
        "dead sink for missing window never detached session"
    );

    // 2. Failing sink whose owning window ("main") still exists must NOT detach.
    let (live_sink, live_rx) = failing_sink_with_signal();
    let live_window_session =
        spawn_sleep_in_window(app.handle(), &state, repo_path, "main", live_sink);
    live_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("failing sink for live window should be invoked");
    let still_attached = attach_session_in_window(
        &state,
        &live_window_session,
        24,
        80,
        noop_sink(),
        Some("main".into()),
    )
    .unwrap_err();
    assert!(
        still_attached.contains("already shown in a tab"),
        "{still_attached}"
    );
}

#[test]
fn dead_sink_recovery_preserves_ownership_for_subsequent_window_teardown() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    let label = "waylode-popout-terminal-race";
    let (gone_sink, gone_rx) = failing_sink_with_signal();
    let session = spawn_sleep_in_window(app.handle(), &state, repo_path, label, gone_sink);
    gone_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("failing sink for missing window should be invoked");

    // Wait for dead-sink recovery to mark the session detached on the host.
    assert!(
        common::env::wait_until(Duration::from_secs(5), || {
            list_sessions(&state)
                .unwrap()
                .into_iter()
                .find(|s| s.id == session)
                .is_some_and(|s| s.detached)
        }),
        "dead-sink recovery did not detach session"
    );

    // Queued window teardown arriving afterward must STILL find and kill the
    // unprotected session because owner_window was preserved.
    let summary = teardown_window_sessions(&state, label);
    assert_eq!(summary.killed, vec![session]);
    assert!(summary.detached.is_empty());
    wait_for_live_count(&state, 0, Duration::from_secs(10));
}

#[test]
fn handle_window_event_destroyed_schedules_popout_teardown_off_ui_thread() {
    let _guard = serial();
    let repo = repo();
    let repo_path = repo.path().to_str().unwrap();
    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());
    let app = tauri::test::mock_builder()
        .manage(state.clone())
        .build(waylode_lib::context())
        .unwrap();
    let popout = WebviewWindowBuilder::new(&app, "waylode-popout-terminal-7", Default::default())
        .build()
        .unwrap();

    // Trap SIGHUP so killing the session requires waiting through the hangup
    // grace period (~2s) before SIGKILL. If handle_window_event ran teardown
    // inline, it would block for the full grace period instead of returning
    // immediately while the control pool finishes asynchronously.
    let (ready_tx, ready_rx) = mpsc::sync_channel(4);
    let ready_sink = OutputSink::channel(Channel::new(move |_| {
        let _ = ready_tx.try_send(());
        Ok(())
    }));
    let _session = spawn_session_recorded_isolated_in_window(
        app.handle(),
        &state,
        repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec![
            "-c".into(),
            "trap '' HUP; echo ready; sleep 60".into(),
        ]),
        None,
        ready_sink,
        SpawnHints::default(),
        None,
        Some("waylode-popout-terminal-7".into()),
    )
    .expect("spawn SIGHUP-trapping shell in popout")
    .id;
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("shell should print ready after installing SIGHUP trap");
    wait_for_live_count(&state, 1, Duration::from_secs(5));

    let started = std::time::Instant::now();
    waylode_lib::desktop::handle_window_event(&popout.as_ref().window(), &WindowEvent::Destroyed);
    let elapsed = started.elapsed();
    assert!(
        elapsed < common::env::coverage_relaxed(Duration::from_millis(500)),
        "handle_window_event blocked the UI thread for {elapsed:?}"
    );
    let live_right_after = list_sessions(&state)
        .unwrap()
        .into_iter()
        .filter(|s| !s.ending)
        .count();
    assert_eq!(
        live_right_after, 1,
        "session should still be alive immediately after non-blocking schedule"
    );

    wait_for_live_count(&state, 0, Duration::from_secs(10));
}
