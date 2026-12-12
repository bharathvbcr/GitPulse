//! Integration tests verifying that closing or reloading a detached terminal
//! popout window (`waylode-popout-terminal-*`) auto-detaches only that
//! window's live PTYs, notifies `"main"`, keeps other windows' sessions
//! streaming uninterrupted, and allows immediate reattachment from `"main"`.
#![cfg(unix)]

mod common;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{Listener, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use waylode_lib::desktop::{
    detach_popout_window_on_reload, handle_window_event, DesktopState,
    TERMINAL_SESSIONS_DETACHED_EVENT,
};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::{
    acknowledge_output, attach_session_for_window, detach_session, detach_window_sessions,
    list_sessions, session_owner_window, shutdown_sessions,
    spawn_session_recorded_isolated_in_window, write_to_session, OutputSink, TerminalSessions,
};

struct TerminalCleanup(TerminalSessions);
impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        if let Err(error) = shutdown_sessions(&self.0) {
            eprintln!("PTY test cleanup incomplete: {error}");
        }
    }
}

fn repo() -> tempfile::TempDir {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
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

fn wait_for_session_output(
    outputs: &Arc<(Mutex<HashMap<String, Vec<u8>>>, Condvar)>,
    session_id: &str,
    needle: &str,
    within: Duration,
) -> bool {
    let (lock, cvar) = &**outputs;
    let deadline = Instant::now() + within;
    let mut guard = lock.lock().unwrap();
    loop {
        if let Some(buf) = guard.get(session_id) {
            if String::from_utf8_lossy(buf).contains(needle) {
                return true;
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (next, timeout) = cvar.wait_timeout(guard, remaining).unwrap();
        guard = next;
        if timeout.timed_out() {
            return guard
                .get(session_id)
                .is_some_and(|buf| String::from_utf8_lossy(buf).contains(needle));
        }
    }
}

#[test]
fn popout_destroy_and_reload_auto_detach_only_owned_ptys_and_notify_main() {
    let repo_dir = repo();
    let repo_path = repo_dir.path().to_str().unwrap().to_string();

    let state = common::terminals();
    let _cleanup = TerminalCleanup(state.clone());

    let app = tauri::test::mock_builder()
        .manage(DesktopState::default())
        .manage(state.clone())
        .build(waylode_lib::context())
        .unwrap();

    let outputs: Arc<(Mutex<HashMap<String, Vec<u8>>>, Condvar)> =
        Arc::new((Mutex::new(HashMap::new()), Condvar::new()));
    let captured_outputs = Arc::clone(&outputs);
    let ack_state = state.clone();
    app.listen("terminal-output", move |event| {
        let data: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        let id = data["id"].as_str().unwrap().to_owned();
        let bytes = STANDARD.decode(data["data_b64"].as_str().unwrap()).unwrap();
        {
            let (lock, cvar) = &*captured_outputs;
            lock.lock()
                .unwrap()
                .entry(id.clone())
                .or_default()
                .extend(&bytes);
            cvar.notify_all();
        }
        let _ = acknowledge_output(&ack_state, &id, bytes.len());
    });

    let main_win = WebviewWindowBuilder::new(&app, "main", WebviewUrl::App("index.html".into()))
        .build()
        .unwrap();
    let popout_one = WebviewWindowBuilder::new(
        &app,
        "waylode-popout-terminal-1",
        WebviewUrl::App("index.html?popout=terminal".into()),
    )
    .build()
    .unwrap();
    let _popout_two = WebviewWindowBuilder::new(
        &app,
        "waylode-popout-terminal-2",
        WebviewUrl::App("index.html?popout=terminal".into()),
    )
    .build()
    .unwrap();

    let desktop = app.state::<DesktopState>();
    desktop.hibernation.set_main_ready(true);

    let detached_events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let captured_events = Arc::clone(&detached_events);
    let _listener = main_win.listen(TERMINAL_SESSIONS_DETACHED_EVENT, move |ev| {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(ev.payload()) {
            captured_events.lock().unwrap().push(parsed);
        }
    });

    // Spawn two shells in popout 1, one in main, and one in popout 2.
    let pop1_a = spawn_session_recorded_isolated_in_window(
        app.handle(),
        &state,
        &repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        None,
        None,
        OutputSink::events(app.handle()),
        Default::default(),
        None,
        "waylode-popout-terminal-1",
    )
    .unwrap();
    let pop1_b = spawn_session_recorded_isolated_in_window(
        app.handle(),
        &state,
        &repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        None,
        None,
        OutputSink::events(app.handle()),
        Default::default(),
        None,
        "waylode-popout-terminal-1",
    )
    .unwrap();
    let main_s = spawn_session_recorded_isolated_in_window(
        app.handle(),
        &state,
        &repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        None,
        None,
        OutputSink::events(app.handle()),
        Default::default(),
        None,
        "main",
    )
    .unwrap();
    let pop2_s = spawn_session_recorded_isolated_in_window(
        app.handle(),
        &state,
        &repo_path,
        None,
        24,
        80,
        Some("/bin/sh".into()),
        None,
        None,
        OutputSink::events(app.handle()),
        Default::default(),
        None,
        "waylode-popout-terminal-2",
    )
    .unwrap();

    // Verify per-window ownership on spawn.
    assert_eq!(
        session_owner_window(&state, &pop1_a.id).as_deref(),
        Some("waylode-popout-terminal-1")
    );
    assert_eq!(
        session_owner_window(&state, &pop1_b.id).as_deref(),
        Some("waylode-popout-terminal-1")
    );
    assert_eq!(
        session_owner_window(&state, &main_s.id).as_deref(),
        Some("main")
    );
    assert_eq!(
        session_owner_window(&state, &pop2_s.id).as_deref(),
        Some("waylode-popout-terminal-2")
    );

    // Concurrent attach from another window is refused while owned by popout 1.
    let blocked = attach_session_for_window(
        &state,
        &pop1_a.id,
        24,
        80,
        OutputSink::events(app.handle()),
        "main",
    );
    assert_eq!(
        blocked.unwrap_err(),
        "This terminal is already shown in a tab."
    );

    // Single-session detach clears owner and permits reattachment to popout 1.
    assert!(detach_session(&state, &pop1_a.id).unwrap());
    assert_eq!(session_owner_window(&state, &pop1_a.id), None);
    attach_session_for_window(
        &state,
        &pop1_a.id,
        24,
        80,
        OutputSink::events(app.handle()),
        "waylode-popout-terminal-1",
    )
    .unwrap();
    assert_eq!(
        session_owner_window(&state, &pop1_a.id).as_deref(),
        Some("waylode-popout-terminal-1")
    );

    // Simulate OS close / destruction of popout 1.
    handle_window_event(&popout_one.as_ref().window(), &WindowEvent::Destroyed);

    // Both popout 1 sessions are detached with cleared owners; main and popout 2 remain attached.
    assert_eq!(session_owner_window(&state, &pop1_a.id), None);
    assert_eq!(session_owner_window(&state, &pop1_b.id), None);
    assert_eq!(
        session_owner_window(&state, &main_s.id).as_deref(),
        Some("main")
    );
    assert_eq!(
        session_owner_window(&state, &pop2_s.id).as_deref(),
        Some("waylode-popout-terminal-2")
    );

    let listed = list_sessions(&state).unwrap();
    let by_id = |id: &str| listed.iter().find(|s| s.id == id).expect("session listed");
    assert!(by_id(&pop1_a.id).detached);
    assert!(by_id(&pop1_b.id).detached);
    assert!(!by_id(&main_s.id).detached);
    assert!(!by_id(&pop2_s.id).detached);

    // Main received TERMINAL_SESSIONS_DETACHED_EVENT naming both released sessions.
    let events = detached_events.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["window_label"], "waylode-popout-terminal-1");
    assert_eq!(events[0]["reason"], "window_destroyed");
    let reported_ids: HashSet<String> = events[0]["session_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        reported_ids,
        HashSet::from([pop1_a.id.clone(), pop1_b.id.clone()])
    );

    // Sessions in main and popout 2 continue streaming output uninterrupted.
    write_to_session(&state, &main_s.id, "echo MAIN_ALIVE_OK\n").unwrap();
    write_to_session(&state, &pop2_s.id, "echo POP2_ALIVE_OK\n").unwrap();
    assert!(wait_for_session_output(
        &outputs,
        &main_s.id,
        "MAIN_ALIVE_OK",
        Duration::from_secs(5)
    ));
    assert!(wait_for_session_output(
        &outputs,
        &pop2_s.id,
        "POP2_ALIVE_OK",
        Duration::from_secs(5)
    ));

    // Reattaching both released sessions from "main" succeeds without error.
    attach_session_for_window(
        &state,
        &pop1_a.id,
        24,
        80,
        OutputSink::events(app.handle()),
        "main",
    )
    .unwrap();
    attach_session_for_window(
        &state,
        &pop1_b.id,
        24,
        80,
        OutputSink::events(app.handle()),
        "main",
    )
    .unwrap();
    assert_eq!(
        session_owner_window(&state, &pop1_a.id).as_deref(),
        Some("main")
    );
    assert_eq!(
        session_owner_window(&state, &pop1_b.id).as_deref(),
        Some("main")
    );
    write_to_session(&state, &pop1_a.id, "echo REATTACHED_OK\n").unwrap();
    assert!(wait_for_session_output(
        &outputs,
        &pop1_a.id,
        "REATTACHED_OK",
        Duration::from_secs(5)
    ));

    // Reloading popout 2 detaches only popout 2's session, leaving main's sessions untouched.
    let reloaded = detach_popout_window_on_reload(app.handle(), "waylode-popout-terminal-2");
    assert_eq!(reloaded, vec![pop2_s.id.clone()]);
    assert_eq!(session_owner_window(&state, &pop2_s.id), None);
    assert_eq!(
        session_owner_window(&state, &main_s.id).as_deref(),
        Some("main")
    );
    assert_eq!(
        session_owner_window(&state, &pop1_a.id).as_deref(),
        Some("main")
    );

    // Reloaded popout 2 can immediately reattach its own session.
    attach_session_for_window(
        &state,
        &pop2_s.id,
        24,
        80,
        OutputSink::events(app.handle()),
        "waylode-popout-terminal-2",
    )
    .unwrap();
    assert_eq!(
        session_owner_window(&state, &pop2_s.id).as_deref(),
        Some("waylode-popout-terminal-2")
    );

    // Detaching a window with no owned sessions is a no-op.
    assert!(detach_window_sessions(&state, "waylode-popout-diff-9").is_empty());
}
