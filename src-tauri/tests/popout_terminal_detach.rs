// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A terminal popout that closes or reloads lets go of the sessions it showed,
//! and only those: they keep running, the main window is told, and any window
//! can show them again.
#![cfg(unix)]

mod common;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tauri::{Listener, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use waylode_lib::desktop::{
    detach_if_window_gone, detach_window, handle_window_event, DesktopState,
    SESSIONS_DETACHED_EVENT,
};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::{
    attach_session, list_sessions, shutdown_sessions, spawn_session, OutputSink, TerminalSessions,
};

const ONE: &str = "waylode-popout-terminal-1";
const TWO: &str = "waylode-popout-terminal-2";

struct Stop(TerminalSessions);
impl Drop for Stop {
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

#[test]
fn a_popout_that_goes_away_releases_only_its_own_sessions_and_tells_main() {
    let repo = repo();
    let state = common::terminals();
    let _stop = Stop(state.clone());
    let app = tauri::test::mock_builder()
        .manage(DesktopState::default())
        .manage(state.clone())
        .build(waylode_lib::context())
        .unwrap();
    let window = |label: &str| {
        WebviewWindowBuilder::new(&app, label, WebviewUrl::App("index.html".into()))
            .build()
            .unwrap()
    };
    let (main, one, _two) = (window("main"), window(ONE), window(TWO));
    app.state::<DesktopState>().hibernation.set_main_ready(true);
    let told: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let hears = told.clone();
    main.listen(SESSIONS_DETACHED_EVENT, move |event| {
        hears
            .lock()
            .unwrap()
            .push(serde_json::from_str(event.payload()).unwrap());
    });

    let sink = |label: &str| OutputSink::events(app.handle()).in_window(label);
    let spawn = |label: &str| {
        spawn_session(
            app.handle(),
            &state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            None,
            None,
            sink(label),
        )
        .unwrap()
        .id
    };
    let show = |id: &str, label: &str| attach_session(&state, id, 24, 80, sink(label));
    // Every session is still listed, so none was stopped.
    let detached = |all: usize| -> HashSet<String> {
        let listed = list_sessions(&state).unwrap();
        assert_eq!(listed.len(), all, "{listed:?}");
        listed
            .into_iter()
            .filter(|s| s.detached)
            .map(|s| s.id)
            .collect()
    };

    let (a, b) = (spawn(ONE), spawn(ONE));
    let (in_main, in_two) = (spawn("main"), spawn(TWO));
    assert_eq!(
        show(&a, "main").unwrap_err(),
        "This terminal is already shown in a tab."
    );

    handle_window_event(&one.as_ref().window(), &WindowEvent::Destroyed);
    let released = HashSet::from([a.clone(), b.clone()]);
    assert_eq!(detached(4), released);
    let heard = std::mem::take(&mut *told.lock().unwrap());
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0].iter().cloned().collect::<HashSet<_>>(), released);

    // Shown in the main window from here on: no longer the closed popout's.
    show(&a, "main").unwrap();
    show(&b, "main").unwrap();
    detach_window(app.handle(), ONE, "closed");
    assert!(detached(4).is_empty());
    assert!(told.lock().unwrap().is_empty(), "nothing was let go");

    // A reload lets go of the popout's own, which its new page can show again.
    detach_window(app.handle(), TWO, "reloaded");
    assert_eq!(detached(4), HashSet::from([in_two.clone()]));
    show(&in_two, TWO).unwrap();
    assert!(show(&in_main, TWO).is_err(), "the main window kept its own");

    // A window that closed while its terminal was starting.
    let late = spawn("waylode-popout-terminal-3");
    detach_if_window_gone(app.handle(), "waylode-popout-terminal-3", &late);
    assert_eq!(detached(5), HashSet::from([late]));
    detach_if_window_gone(app.handle(), TWO, &in_two);
    assert_eq!(detached(5).len(), 1, "an open window keeps its sessions");
}
