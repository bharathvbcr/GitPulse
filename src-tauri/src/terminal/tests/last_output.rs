// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a program prints right before it exits is delivered, whenever the
//! reader happens to notice the exit.
use super::{init_test_repo, wait_until};
use crate::terminal::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn contains(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|window| window == what)
}

/// The defect: the reader found the terminal dry, then asked whether the program
/// had exited, and ended without another read. A line printed between the two was
/// lost, from the view and from the saved output.
///
/// The program prints it here while the reader is still delivering the line
/// before, which is after the read that found nothing more and before the question.
#[cfg(target_os = "linux")]
#[test]
fn output_printed_just_before_the_exit_is_noticed_is_not_lost() {
    assert!(print_a_line_as_the_reader_asks(), "the exit was not raced");
}

/// Not the regression test: this passes with or without the reader's extra read.
/// A Mac lets a program exit only once its output is read, so the race above does
/// not happen there. It checks that both lines arrive and the session still ends.
#[cfg(not(target_os = "linux"))]
#[test]
fn the_last_line_arrives_where_the_exit_race_is_not_exercised() {
    let raced = print_a_line_as_the_reader_asks();
    eprintln!("exit raced: {raced}");
}

/// Runs the program above and checks that both its lines were delivered. Returns
/// whether it had exited while the reader was still delivering the first.
fn print_a_line_as_the_reader_asks() -> bool {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let (first, second) = (dir.path().join("first"), dir.path().join("second"));
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    // The engine itself: its reader calls this view, so the view can hold it.
    let engine = Engine::default();
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app.handle(),
        Arc::default(),
        Arc::new(session_ledger::SessionLedger::in_memory()),
    ));
    let seen: Arc<Mutex<Vec<u8>>> = Arc::default();
    let raced = Arc::new(AtomicBool::new(false));
    // Taken by the view as it is shown the first line.
    type Held = (ClosingGuard, Arc<Mutex<Box<dyn Child + Send + Sync>>>);
    let held: Arc<Mutex<Option<Held>>> = Arc::default();
    let view = {
        let (seen, raced, held, second) =
            (seen.clone(), raced.clone(), held.clone(), second.clone());
        OutputSink::from_fn(move |_, data| {
            let Some(data) = data else { return Ok(()) };
            seen.lock().unwrap().extend_from_slice(data);
            if !contains(data, b"line-one") {
                return Ok(());
            }
            if let Some((closing, child)) = held.lock().unwrap().take() {
                drop(closing);
                std::fs::write(&second, b"").unwrap();
                // Some systems let a program exit only once its output is read.
                // There is no such race there, and this runs out.
                let exited = wait_until(Duration::from_secs(5), || child_has_exited(&child));
                raced.store(exited, Ordering::SeqCst);
            }
            Ok(())
        })
    };
    let script = format!(
        "while [ ! -e '{}' ]; do sleep 0.01; done; echo line-one; \
         while [ ! -e '{}' ]; do sleep 0.01; done; echo line-two",
        first.display(),
        second.display()
    );
    let id = next_session_id();
    engine::start_session(
        &engine,
        SpawnRequest {
            session_id: id.clone(),
            place: Place::Repo {
                repo_path: dir.path().to_str().unwrap().into(),
                start_dir: None,
            },
            rows: 24,
            cols: 80,
            program: Some("/bin/sh".into()),
            args: Some(vec!["-c".into(), script]),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        },
        view,
        events,
        None,
    )
    .unwrap();
    // While a close is under way the reader laps and keeps the exit question for
    // later. So after a lap it asks as soon as it is allowed to.
    let (session, wakeups, writer) = {
        let sessions = engine.lock_sessions();
        let entry = sessions.get(&id).expect("the session is running");
        (
            (ClosingGuard::enter(&entry.closing), entry.child.clone()),
            entry.wakeups.clone(),
            entry.writer.clone(),
        )
    };
    *held.lock().unwrap() = Some(session);
    // A sleeping reader notices the close only once something wakes it: here
    // the terminal's echo of a key.
    writer.lock().unwrap().write_all(b"x").unwrap();
    let laps = wakeups.load(Ordering::Relaxed);
    assert!(
        wait_until(Duration::from_secs(10), || {
            wakeups.load(Ordering::Relaxed) >= laps + 3
        }),
        "the reader does not lap during a close"
    );
    std::fs::write(&first, b"").unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || engine::list_sessions(&engine)
            .unwrap()
            .is_empty()),
        "the session did not end"
    );
    let seen = seen.lock().unwrap();
    assert!(
        contains(&seen, b"line-one") && contains(&seen, b"line-two"),
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    raced.load(Ordering::SeqCst)
}
