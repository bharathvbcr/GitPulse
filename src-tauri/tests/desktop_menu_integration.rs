// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The desktop shell's menu and open handling, driven on a real app handle.
//!
//! These take an `AppHandle<R>` and so were previously unreachable from a
//! test, leaving desktop/mod.rs at 13% and its menu wiring — the path the
//! native menu, the recent list and macOS file-open events all travel —
//! exercised only through the running application. Tauri's MockRuntime
//! supplies the handle, so the real functions run against real state.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::path::Path;
use std::process::Command;
use tauri::Manager;
use tempfile::TempDir;
use waylode_lib::desktop::{
    cmd_take_pending_open, handle_menu_event, queue_and_emit_open, DesktopState,
};
use waylode_lib::procguard::LockedSpawn;

fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
    tauri::test::mock_builder()
        .manage(DesktopState::default())
        .build(waylode_lib::context())
        .expect("mock app builds")
}

#[test]
fn added_menu_commands_emit_the_exact_frontend_payload_once() {
    use std::sync::{Arc, Mutex};
    use tauri::Listener;

    let app = mock_app();
    let received = Arc::new(Mutex::new(Vec::new()));
    let listener_received = Arc::clone(&received);
    let listener = app.listen(waylode_lib::desktop::MENU_EVENT, move |event| {
        let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        listener_received.lock().unwrap().push(payload);
    });
    let ids = [
        "shortcuts",
        "diagnostics",
        "documentation",
        "release-notes",
        "report-issue",
        "setup-tools",
        "zoom-in",
        "zoom-out",
        "check-updates",
    ];
    for id in ids {
        handle_menu_event(app.handle(), id);
    }
    for id in [
        "section:work:diff",
        "section:history:diff:extra",
        "section:",
        "unknown",
        "reset-zoom",
        "section:history:diff",
        "stage-all",
        "activate-repo:/not-open",
        "open-recent:/not-recent",
        "focus-agent:",
        "focus-agent:not-waiting",
    ] {
        handle_menu_event(app.handle(), id);
    }
    let expected: Vec<_> = ids
        .iter()
        .map(|id| serde_json::json!({"id": id, "path": null, "repo_path": null}))
        .collect();
    assert_eq!(*received.lock().unwrap(), expected);
    app.unlisten(listener);
}

fn init_repo(dir: &Path) {
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "T"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(dir)
            .output_locked()
            .expect("git on PATH");
        assert!(out.status.success(), "git {args:?} failed");
    }
}

// `install_menu` is not exercised here: muda creates menu items on the main
// thread only, and Rust test harnesses run cases on worker threads, so calling
// it panics inside the platform layer rather than telling us anything about
// this code. The separate native_menu_main_thread target exercises it.

#[test]
fn an_unrecognised_menu_id_is_ignored_rather_than_panicking() {
    // Menu ids arrive as strings from the platform. An id this build does not
    // know must be dropped quietly, not abort the event loop.
    let app = mock_app();
    for id in [
        "",
        "not-a-known-action",
        "tab-",
        "tab-nonexistent",
        "\u{0}",
        "🙂",
    ] {
        handle_menu_event(app.handle(), id);
    }
}

// `cmd_set_recent_menu` takes a concrete `AppHandle` rather than a generic
// one, so MockRuntime cannot supply it and the recent-list path stays out of
// reach here — the same limitation recorded for the IPC bridge registry.

#[test]
fn a_delivered_open_event_leaves_nothing_queued_behind() {
    // The pending slot is a fallback for a frontend listener that has not
    // mounted yet. Once a page that listens got the event the slot is cleared,
    // because a late `cmd_take_pending_open` would otherwise open the same
    // repository a second time.
    let dir = TempDir::new().expect("tempdir");
    init_repo(dir.path());
    let app = mock_app();
    let _main =
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::App("index.html".into()))
            .build()
            .expect("main window");
    app.state::<DesktopState>().hibernation.set_main_ready(true);

    queue_and_emit_open(app.handle(), dir.path());
    assert!(
        cmd_take_pending_open(app.state::<DesktopState>()).is_none(),
        "a delivered open must not also sit in the fallback slot"
    );
}

#[test]
fn the_fallback_slot_hands_a_repository_over_exactly_once() {
    // The undelivered path: a folder opened before any window exists. The emit
    // succeeds, but nobody listens yet, so the repository must wait for the
    // page, which takes it once and then finds nothing, or a remount would
    // reopen it.
    let dir = TempDir::new().expect("tempdir");
    init_repo(dir.path());
    let app = mock_app();
    assert!(
        cmd_take_pending_open(app.state::<DesktopState>()).is_none(),
        "starts empty"
    );

    queue_and_emit_open(app.handle(), dir.path());
    let taken = cmd_take_pending_open(app.state::<DesktopState>())
        .expect("a page that starts later still gets the repository");
    assert_eq!(
        std::path::Path::new(&taken).file_name(),
        dir.path().file_name()
    );
    assert!(cmd_take_pending_open(app.state::<DesktopState>()).is_none());
}

#[test]
fn opening_a_path_that_is_not_a_repository_queues_nothing() {
    let plain = TempDir::new().expect("tempdir");
    let app = mock_app();
    queue_and_emit_open(app.handle(), plain.path());
    assert!(
        cmd_take_pending_open(app.state::<DesktopState>()).is_none(),
        "a non-repository must not be queued as one"
    );
}

/// Rust listeners hear every event, once and in the order each thread sent them,
/// whatever else is being sent. `framework/tauri/src/event/listener.rs` keeps an
/// event sent while another is under way; upstream ran it only after a later event
/// that had a Rust listener, so it could wait for good. The page hears events by
/// another path. Rust listeners are used by these integration tests, and terminal
/// output that never reached one failed them now and then.
mod event_delivery {
    use super::mock_app;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tauri::{Emitter, Listener};

    fn arrives(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "{what} never arrived");
            std::thread::yield_now();
        }
    }

    #[test]
    fn an_event_sent_beside_one_nobody_listens_for_is_not_left_waiting() {
        let built = mock_app();
        let app = built.handle();
        let heard = Arc::new(AtomicUsize::new(0));
        let count = heard.clone();
        app.listen("heard", move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    app.emit("unheard", ()).unwrap();
                }
            });
            let _stop = Stop(&done);
            for sent in 1..=20_000 {
                app.emit("heard", ()).unwrap();
                arrives("an event", || heard.load(Ordering::SeqCst) == sent);
            }
        });
    }

    /// Lets the other thread end when an assertion fails, so the test reports it.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn busy_threads_and_listener_changes_neither_lose_repeat_nor_reorder_events() {
        const THREADS: usize = 4;
        const EACH: usize = 2_000;
        let built = mock_app();
        let app = built.handle();
        let heard: Arc<Mutex<Vec<Vec<usize>>>> = Arc::new(Mutex::new(vec![Vec::new(); THREADS]));
        let seen = heard.clone();
        app.listen("numbered", move |event| {
            let (thread, number): (usize, usize) = serde_json::from_str(event.payload()).unwrap();
            seen.lock().unwrap()[thread].push(number);
        });
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Bounded, so a queue that is never emptied fails the test instead of
                // filling the machine's memory.
                for _ in 0..100_000 {
                    if done.load(Ordering::SeqCst) {
                        break;
                    }
                    let id = app.listen("numbered", |_| {});
                    app.unlisten(id);
                }
            });
            let _stop = Stop(&done);
            let senders: Vec<_> = (0..THREADS)
                .map(|thread| {
                    scope.spawn(move || {
                        for number in 0..EACH {
                            app.emit("numbered", (thread, number)).unwrap();
                        }
                    })
                })
                .collect();
            for sender in senders {
                sender.join().unwrap();
            }
            arrives("an event", || {
                heard.lock().unwrap().iter().map(Vec::len).sum::<usize>() >= THREADS * EACH
            });
        });
        for numbers in heard.lock().unwrap().iter() {
            assert!(numbers.iter().copied().eq(0..EACH), "{numbers:?}");
        }
    }

    /// An emit that has taken over many actions makes other threads wait for its end, and
    /// here its end waits for one of them.
    #[test]
    fn a_listener_can_wait_for_a_thread_that_sends_many_events() {
        // Twice as many as `TAKEN_OVER` in the framework's `listener.rs`.
        const MANY: usize = 128;
        let app = mock_app();
        let heard: Arc<Mutex<Vec<usize>>> = Arc::default();
        let seen = heard.clone();
        app.listen("number", move |event| {
            let number = event.payload().parse().unwrap();
            seen.lock().unwrap().push(number);
        });
        let handle = app.handle().clone();
        app.listen("start", move |_| {
            let handle = handle.clone();
            let sender = std::thread::spawn(move || {
                for number in 0..MANY {
                    handle.emit("number", number).unwrap();
                }
            });
            sender.join().unwrap();
        });
        // On a thread of its own, so that an emit that never ends fails the test.
        let handle = app.handle().clone();
        let start = std::thread::spawn(move || handle.emit("start", ()).unwrap());
        arrives("the end of the emit", || start.is_finished());
        start.join().unwrap();
        let heard = heard.lock().unwrap();
        assert!(heard.iter().copied().eq(0..MANY), "{heard:?}");
    }

    /// Sends an event when it is dropped, as a listener that owns something can.
    struct SendsOnDrop(tauri::AppHandle<tauri::test::MockRuntime>);
    impl Drop for SendsOnDrop {
        fn drop(&mut self) {
            self.0.emit("dropped", ()).unwrap();
        }
    }

    #[test]
    fn a_listener_may_use_events_itself_and_what_it_does_happens_in_order() {
        let app = mock_app();
        let log: Arc<Mutex<Vec<&str>>> = Arc::default();
        let note = |name: &'static str| {
            let log = log.clone();
            move |_: tauri::Event| log.lock().unwrap().push(name)
        };
        app.listen("dropped", note("dropped"));
        let owner = SendsOnDrop(app.handle().clone());
        let owning = app.listen("other", move |_| {
            let _ = &owner;
        });
        let (handle, late) = (app.handle().clone(), note("late"));
        app.once("start", move |_| {
            handle.unlisten(owning);
            handle.listen("late", late);
            handle.emit("late", ()).unwrap();
        });
        app.emit("start", ()).unwrap();
        // Removing the owner sends its event after the one already waiting.
        assert_eq!(*log.lock().unwrap(), ["late", "dropped"]);

        // The same removal outside any event.
        let owner = SendsOnDrop(app.handle().clone());
        let owning = app.listen("other", move |_| {
            let _ = &owner;
        });
        app.unlisten(owning);
        assert_eq!(*log.lock().unwrap(), ["late", "dropped", "dropped"]);
    }
}

/// A refusal of an unknown id names it, in the message for a person and as
/// `MenuActionRefused` with `detail.id` for the frontend, which strips that
/// one entry and resends. It used to be a bare sentence: when the view
/// registry gained a section `SECTION_MENUS` lacked, every update was refused
/// and the whole menu froze on stale data with nothing naming the culprit.
#[test]
fn an_unknown_action_refusal_names_the_id_it_refused() {
    use waylode_lib::desktop::actions;
    use waylode_lib::desktop::state::{
        MenuLabel, MenuState, MAX_REFUSED_ID_DETAIL_BYTES, REFUSED_ID_MAX_CHARS,
        UNKNOWN_ACTION_ERROR,
    };
    use waylode_lib::ipc_error::IpcErrorKind;

    let refusal = |mutate: &dyn Fn(&mut MenuState)| {
        let mut state = MenuState::default();
        mutate(&mut state);
        state.validate_for_ipc().unwrap_err()
    };

    for (mutate, id) in [
        (
            &(|s: &mut MenuState| s.enabled.push("section:insights:retired".into()))
                as &dyn Fn(&mut MenuState),
            "section:insights:retired",
        ),
        (
            &|s: &mut MenuState| s.checked.push(actions::FETCH.into()),
            "fetch",
        ),
        (
            &|s: &mut MenuState| s.tray_summary.id = actions::FETCH.into(),
            "fetch",
        ),
        // Labels are sent for disabled items too, and shortcuts for every
        // rebound one, so either can be the only list that names the id.
        (
            &|s: &mut MenuState| {
                s.labels.push(MenuLabel {
                    id: "retired-label".into(),
                    text: "Retired".into(),
                })
            },
            "retired-label",
        ),
        (
            &|s: &mut MenuState| {
                s.accelerators
                    .insert("retired-shortcut".into(), "Cmd+9".into());
            },
            "retired-shortcut",
        ),
    ] {
        let error = refusal(mutate);
        assert_eq!(error.kind, IpcErrorKind::MenuActionRefused, "{id}");
        assert_eq!(error.message, format!("{UNKNOWN_ACTION_ERROR}: {id}"));
        assert_eq!(error.detail, Some(serde_json::json!({ "id": id })));
    }

    // A hostile id is bounded in the message and cannot split a log line;
    // one too long to echo verbatim carries no detail, so nothing strips it.
    let hostile = format!("x\n{}", "y".repeat(10_000));
    let error = refusal(&|s: &mut MenuState| s.enabled.push(hostile.clone()));
    let shown = error
        .message
        .strip_prefix(&format!("{UNKNOWN_ACTION_ERROR}: "))
        .unwrap();
    assert_eq!(shown.chars().count(), REFUSED_ID_MAX_CHARS);
    assert!(shown.starts_with("x\u{FFFD}y"));
    assert!(!error.message.contains('\n'));
    assert!(hostile.len() > MAX_REFUSED_ID_DETAIL_BYTES);
    assert_eq!(error.kind, IpcErrorKind::Unclassified);
    assert_eq!(error.detail, None);

    // A known id with a bad value is not an unknown id: nothing to strip.
    let error = refusal(&|s: &mut MenuState| {
        s.accelerators.insert(actions::FETCH.into(), String::new());
    });
    assert_eq!(error.kind, IpcErrorKind::Unclassified);
    assert_eq!(error.message, "Native menu accelerator override is invalid");

    // Any other refusal stays unclassified, even when an unknown id is also present.
    let error = refusal(&|s: &mut MenuState| {
        s.enabled.push("not-an-action".into());
        s.status.tone = "loud".into();
    });
    assert_eq!(error.kind, IpcErrorKind::Unclassified);
    assert_eq!(error.message, "Invalid status card presentation");
}
