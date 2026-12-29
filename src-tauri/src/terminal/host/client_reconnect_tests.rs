// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reconnect tests for the host client, in a `*_tests.rs` file so the
//! repository scans (`tests/supervised_threads.rs`, the sleep list in
//! `tests/hermetic_contract.rs`) read them as test code.

use super::*;
use crate::terminal::host::proto::{decode, read_frame, write_frame};
use std::os::unix::net::UnixListener;

#[test]
fn reconnect_delays_span_wake_window_with_bounded_jitter() {
    let base_total: Duration = RECONNECT_DELAYS.iter().copied().sum();
    assert!(
        base_total >= Duration::from_secs(25) && base_total <= Duration::from_secs(35),
        "expected ~30s total wake backoff, got {base_total:?}"
    );
    assert_eq!(jittered_reconnect_delay(Duration::ZERO, 0), Duration::ZERO);
    for (attempt, base) in RECONNECT_DELAYS.iter().enumerate().skip(1) {
        let jittered = jittered_reconnect_delay(*base, attempt);
        let min = Duration::from_millis((base.as_millis() as u64 * 800) / 1000);
        let max = Duration::from_millis((base.as_millis() as u64 * 1200) / 1000);
        assert!(
            jittered >= min && jittered <= max,
            "attempt {attempt}: {jittered:?} not in [{min:?}, {max:?}]"
        );
    }
}

#[test]
fn temporary_outage_past_old_2s_window_reconnects_and_revouches() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let accepts = Arc::new(AtomicUsize::new(0));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();

    let bind_and_serve =
        |socket_path: &std::path::Path,
         stop: &Arc<AtomicBool>,
         accepts: &Arc<AtomicUsize>,
         writers: &Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>| {
            let listener = UnixListener::bind(socket_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = stop.clone();
            let accepts = accepts.clone();
            let writers = writers.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    accepts.fetch_add(1, Ordering::AcqRel);
                    let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                    writers.lock().unwrap().push(writer.clone());
                    std::thread::spawn(move || {
                        while let Ok(Some((header, _))) = read_frame(&mut stream) {
                            let Ok(env) = decode::<Envelope>(&header) else {
                                break;
                            };
                            let ok = match env.request {
                                Request::Hello { .. } => serde_json::json!({
                                    "protocol": PROTOCOL,
                                    "build": crate::updates::CURRENT_VERSION,
                                    "pid": std::process::id(),
                                    "sessions": 1
                                }),
                                Request::List => serde_json::json!([{
                                    "id": "term-wake",
                                    "shell": "sh",
                                    "cwd": "/",
                                    "repo": "/",
                                    "launcher": null,
                                    "run_id": null,
                                    "detached": false,
                                    "ending": false,
                                    "parent_session_id": null,
                                    "title": null,
                                    "quiet_ms": null,
                                    "protected": false
                                }]),
                                Request::Receipts => serde_json::json!([]),
                                _ => serde_json::Value::Null,
                            };
                            let reply = HostFrame::Reply {
                                id: env.id,
                                ok: Some(ok),
                                error: None,
                            };
                            if write_frame(&mut *writer.lock().unwrap(), &reply, &[]).is_err() {
                                break;
                            }
                        }
                    });
                }
            });
        };

    let gen1_stop = Arc::new(AtomicBool::new(false));
    bind_and_serve(&socket, &gen1_stop, &accepts, &writers);

    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let sessions = crate::terminal::TerminalSessions::with_host(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    sessions.bind_app(app.handle());
    sessions.connect_host().unwrap();
    assert_eq!(sessions.host.holds_session("term-wake"), Some(true));

    // Take the host offline for 2.6s (longer than the old 2s reconnect cap),
    // simulating a transient sleep/wake disconnect before the socket returns.
    gen1_stop.store(true, Ordering::Release);
    let _ = std::fs::remove_file(&socket);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
    std::thread::sleep(Duration::from_millis(2600));

    // Restore the host listener and verify the backoff reconnect revouches.
    bind_and_serve(&socket, &stop, &accepts, &writers);
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        if sessions.host.holds_session("term-wake") == Some(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        sessions.host.holds_session("term-wake"),
        Some(true),
        "host returned after >2s outage and must re-adopt and vouch"
    );
    stop.store(true, Ordering::Release);
}

/// The defect: a tracked takeover the host turned down left the session marked
/// as shown, so every later attach was refused with "already shown in a tab"
/// and a live session could not be opened again.
#[test]
fn a_tracked_takeover_the_host_refuses_leaves_the_session_attachable() {
    let dir = tempfile::Builder::new()
        .prefix("wt")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let listener =
        UnixListener::bind(dir.path().join(super::super::socket_name(PROTOCOL))).unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        while let Ok(Some((header, _))) = read_frame(&mut stream) {
            let env: Envelope = decode(&header).unwrap();
            let (ok, error) = match env.request {
                Request::Hello { .. } => (
                    Some(serde_json::json!({
                        "protocol": PROTOCOL,
                        "build": crate::updates::CURRENT_VERSION,
                        "pid": std::process::id(),
                        "sessions": 1
                    })),
                    None,
                ),
                Request::List => (
                    Some(serde_json::json!([{
                        "id": "term-tracked",
                        "shell": "sh",
                        "cwd": "/",
                        "repo": "/",
                        "launcher": null,
                        "run_id": "run-tracked",
                        "detached": true,
                        "ending": false,
                        "parent_session_id": null,
                        "title": null,
                        "quiet_ms": null,
                        "protected": false
                    }])),
                    None,
                ),
                Request::Receipts => (Some(serde_json::json!([])), None),
                Request::AttachTracked { .. } => (Some(serde_json::Value::Null), None),
                Request::Attach { .. } => (None, Some("the host was asked".to_owned())),
                _ => (Some(serde_json::Value::Null), None),
            };
            let reply = HostFrame::Reply {
                id: env.id,
                ok,
                error,
            };
            if write_frame(&mut stream, &reply, &[]).is_err() {
                break;
            }
        }
    });
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let sessions = crate::terminal::TerminalSessions::with_host(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    sessions.bind_app(app.handle());
    sessions.connect_host().unwrap();
    let sink = || OutputSink::from_fn(|_, _| Ok(()));
    assert!(sessions
        .host
        .attach_tracked("run-tracked", 24, 80, sink())
        .is_none());
    let error = sessions
        .host
        .attach("term-tracked", 24, 80, sink())
        .unwrap_err();
    assert_eq!(error, "the host was asked");
}

/// What the host was asked and the views were told, in order.
#[derive(Default)]
struct Told {
    log: Mutex<Vec<String>>,
    said: std::sync::Condvar,
}

impl Told {
    fn say(&self, line: String) {
        self.log.lock().unwrap().push(line);
        self.said.notify_all();
    }

    fn count(&self, line: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| *l == line)
            .count()
    }

    fn clear(&self) {
        self.log.lock().unwrap().clear();
    }

    /// Waits until `line` has been said, and returns everything said so far.
    fn wait_for(&self, line: &str) -> Vec<String> {
        let (log, timeout) = self
            .said
            .wait_timeout_while(self.log.lock().unwrap(), Duration::from_secs(15), |log| {
                !log.iter().any(|l| l == line)
            })
            .unwrap();
        assert!(!timeout.timed_out(), "{line:?} was never said: {log:?}");
        log.clone()
    }
}

impl SessionEvents for Told {
    fn loss(&self, loss: TerminalLossPayload) {
        self.say(match loss.kind {
            Some(TerminalLossKind::ScreenReset) => format!("reset {}", loss.id),
            _ => format!("{}: {}", loss.id, loss.message),
        });
    }
    fn notice(&self, _: crate::alerts::Notice) {}
    fn scan_drops(&self, _: u64) {}
    fn exit(&self, _: SessionEnded) {}
}

/// A host whose sessions are always listed as detached, as they are to an app
/// that has just reconnected, and which refuses what it is told to.
struct RefusingHost {
    dir: tempfile::TempDir,
    told: Arc<Told>,
    /// How many more times each request ("size term-a") is refused.
    refuse: Arc<Mutex<HashMap<String, usize>>>,
    writers: Arc<Mutex<Vec<UnixStream>>>,
    stop: Arc<AtomicBool>,
}

impl RefusingHost {
    fn start(sessions: &'static [&'static str]) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("wr")
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap();
        let listener =
            UnixListener::bind(dir.path().join(super::super::socket_name(PROTOCOL))).unwrap();
        let host = Self {
            dir,
            told: Arc::default(),
            refuse: Arc::default(),
            writers: Arc::default(),
            stop: Arc::default(),
        };
        let (told, refuse, writers, stop) = (
            host.told.clone(),
            host.refuse.clone(),
            host.writers.clone(),
            host.stop.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let mut stream = stream.unwrap();
                writers.lock().unwrap().push(stream.try_clone().unwrap());
                let (told, refuse) = (told.clone(), refuse.clone());
                std::thread::spawn(move || {
                    while let Ok(Some((header, _))) = read_frame(&mut stream) {
                        let env: Envelope = decode(&header).unwrap();
                        let answer = answer(sessions, env.request, &told, &refuse);
                        let (ok, error) = match answer {
                            Ok(ok) => (Some(ok), None),
                            Err(error) => (None, Some(error)),
                        };
                        let reply = HostFrame::Reply {
                            id: env.id,
                            ok,
                            error,
                        };
                        if write_frame(&mut stream, &reply, &[]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        host
    }

    /// An app that shows every one of `sessions` in a view.
    fn app_showing(&self, sessions: &[&str]) -> HostClient {
        let client = HostClient::new(HostConfig {
            dir: self.dir.path().to_path_buf(),
            binary: Some("/nonexistent/waylode-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        });
        client.set_events(self.told.clone());
        client.connect().unwrap();
        for session in sessions {
            client.attach(session, 24, 80, nowhere()).unwrap();
        }
        self.told.clear();
        client
    }

    fn refuse(&self, request: &str, times: usize) {
        self.refuse
            .lock()
            .unwrap()
            .insert(request.to_owned(), times);
    }

    /// Ends every connection; the app reconnects at once.
    fn drop_connections(&self) {
        for stream in self.writers.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for RefusingHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = UnixStream::connect(self.dir.path().join(super::super::socket_name(PROTOCOL)));
    }
}

fn answer(
    sessions: &[&str],
    request: Request,
    told: &Told,
    refuse: &Mutex<HashMap<String, usize>>,
) -> Result<serde_json::Value, String> {
    let ask = |request: String| {
        told.say(request.clone());
        match refuse.lock().unwrap().get_mut(&request) {
            Some(left) if *left > 0 => {
                *left -= 1;
                Err("the host is busy".to_owned())
            }
            _ => Ok(()),
        }
    };
    Ok(match request {
        Request::Hello { .. } => serde_json::json!({
            "protocol": PROTOCOL,
            "build": crate::updates::CURRENT_VERSION,
            "pid": std::process::id(),
            "sessions": sessions.len(),
            "encrypts_saved_output": true,
            "reports_prompts": true,
            "withholds_env": true
        }),
        Request::List => sessions
            .iter()
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "shell": "sh",
                    "cwd": "/",
                    "repo": "/",
                    "launcher": null,
                    "run_id": null,
                    "detached": true,
                    "ending": false,
                    "parent_session_id": null,
                    "title": null,
                    "quiet_ms": null,
                    "protected": false
                })
            })
            .collect(),
        Request::Receipts | Request::OrchestrationSnapshot { .. } => serde_json::json!([]),
        Request::Size { session } => {
            ask(format!("size {session}"))?;
            serde_json::json!([24, 80])
        }
        Request::Attach { session, .. } => {
            ask(format!("attach {session}"))?;
            serde_json::json!({ "id": session, "shell": "sh", "cwd": "/" })
        }
        Request::Detach { .. } => serde_json::json!(true),
        _ => serde_json::Value::Null,
    })
}

/// The defect: one refused `Size` or `Attach` after a reconnect and the tab
/// never got output again, having been told its screen was redrawn.
#[test]
fn a_reattach_the_host_refuses_once_is_tried_again() {
    let redrawn = format!("term-a: {REATTACHED_NOTICE}");
    for (refused, expected) in [
        (
            "size term-a",
            vec![
                "size term-a",
                "size term-a",
                "reset term-a",
                "attach term-a",
                &redrawn,
            ],
        ),
        (
            "attach term-a",
            vec![
                "size term-a",
                "reset term-a",
                "attach term-a",
                "size term-a",
                "reset term-a",
                "attach term-a",
                &redrawn,
            ],
        ),
    ] {
        let host = RefusingHost::start(&["term-a"]);
        let client = host.app_showing(&["term-a"]);
        host.refuse(refused, 1);
        host.drop_connections();
        assert_eq!(host.told.wait_for(&redrawn), expected, "{refused}");
        assert!(client.is_attached("term-a"), "{refused}");
        client.disconnect();
    }
}

#[test]
fn a_reattach_that_keeps_failing_is_said_once_and_tried_again_on_the_next_reconnect() {
    let host = RefusingHost::start(&["term-bad", "term-good"]);
    let client = host.app_showing(&["term-bad", "term-good"]);
    let (redrawn, failed) = (
        format!("term-bad: {REATTACHED_NOTICE}"),
        format!("term-bad: {REATTACH_FAILED_NOTICE}"),
    );
    host.refuse("attach term-bad", usize::MAX);
    host.drop_connections();
    host.told.wait_for(&failed);
    assert_eq!(
        host.told.count("attach term-bad"),
        1 + REATTACH_RETRY_DELAYS.len()
    );
    assert_eq!(host.told.count(&redrawn), 0, "never said to be redrawn");
    assert_eq!(
        host.told.count(&format!("term-good: {REATTACHED_NOTICE}")),
        1,
        "another session's trouble is not this one's"
    );
    assert!(!client.is_attached("term-bad"));
    assert!(client.is_attached("term-good"));

    host.refuse("attach term-bad", 0);
    host.drop_connections();
    host.told.wait_for(&redrawn);
    assert_eq!(host.told.count(&failed), 1);
    assert!(client.is_attached("term-bad"));
    client.disconnect();
}

#[test]
fn a_tab_that_detaches_is_not_reattached() {
    let host = RefusingHost::start(&["term-a"]);
    let client = host.app_showing(&["term-a"]);
    host.refuse("size term-a", usize::MAX);
    host.drop_connections();
    host.told.wait_for("size term-a");
    client.detach("term-a").unwrap();
    let asked = host.told.count("size term-a");
    std::thread::sleep(Duration::from_millis(800));
    // One attempt may have been past its check when the tab detached.
    assert!(host.told.count("size term-a") <= asked + 1);
    assert_eq!(
        host.told
            .count(&format!("term-a: {REATTACH_FAILED_NOTICE}")),
        0
    );
    assert!(!client.is_attached("term-a"));
    client.disconnect();
}

/// A popout closed or reloaded while its session waits to be shown again: the
/// wait ends with it, or the session is handed to a view that is gone.
#[test]
fn a_window_that_goes_while_its_session_waits_is_not_shown_it_again() {
    const POPOUT: &str = "waylode-popout-terminal-1";
    let host = RefusingHost::start(&["term-popout", "term-main"]);
    let client = host.app_showing(&[]);
    for (session, window) in [("term-popout", POPOUT), ("term-main", "main")] {
        client
            .attach(session, 24, 80, nowhere().in_window(window))
            .unwrap();
    }
    host.told.clear();
    // Sessions are taken over in listing order, so this comes after the popout's.
    let main_redrawn = format!("term-main: {REATTACHED_NOTICE}");
    host.refuse("size term-popout", usize::MAX);
    host.drop_connections();
    host.told.wait_for(&main_redrawn);
    assert!(!client.is_attached("term-popout"), "it waits");

    assert_eq!(client.detach_window(POPOUT), ["term-popout"]);
    assert!(client.detach_window(POPOUT).is_empty(), "already let go");

    host.refuse("size term-popout", 0);
    host.told.clear();
    host.drop_connections();
    host.told.wait_for(&main_redrawn);
    assert_eq!(host.told.count("attach term-popout"), 0);
    client
        .attach("term-popout", 24, 80, nowhere().in_window("main"))
        .unwrap();
    client.disconnect();
}

/// Skipped output keeps the shape every host and app already speaks.
#[test]
fn a_loss_names_its_kind_only_when_it_has_one() {
    let skipped = TerminalLossPayload::skipped("t", "m");
    let wire = serde_json::json!({ "id": "t", "message": "m" });
    assert_eq!(serde_json::to_value(&skipped).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<TerminalLossPayload>(wire).unwrap(),
        skipped
    );
    assert_eq!(
        serde_json::to_value(TerminalLossKind::ScreenReset).unwrap(),
        "screen_reset"
    );
    assert_eq!(
        serde_json::to_value(TerminalLossKind::Status).unwrap(),
        "status"
    );
}
