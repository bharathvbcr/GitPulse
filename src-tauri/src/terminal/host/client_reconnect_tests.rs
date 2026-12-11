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

#[test]
fn reconnect_with_detached_viewed_session_signals_reattach_without_size_rpc_and_recovers() {
    use tauri::Listener as _;

    let dir = tempfile::Builder::new()
        .prefix("ra")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let size_calls = Arc::new(AtomicUsize::new(0));
    let attach_calls: Arc<Mutex<Vec<(String, u16, u16)>>> = Arc::default();
    let fail_first_attach = Arc::new(AtomicBool::new(true));
    let list_detached = Arc::new(AtomicBool::new(false));

    let bind_and_serve = |socket_path: &std::path::Path,
                          stop: &Arc<AtomicBool>,
                          writers: &Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>,
                          size_calls: &Arc<AtomicUsize>,
                          attach_calls: &Arc<Mutex<Vec<(String, u16, u16)>>>,
                          fail_first_attach: &Arc<AtomicBool>,
                          list_detached: &Arc<AtomicBool>| {
        let listener = UnixListener::bind(socket_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = stop.clone();
        let writers = writers.clone();
        let size_calls = size_calls.clone();
        let attach_calls = attach_calls.clone();
        let fail_first_attach = fail_first_attach.clone();
        let list_detached = list_detached.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                writers.lock().unwrap().push(writer.clone());
                let size_calls = size_calls.clone();
                let attach_calls = attach_calls.clone();
                let fail_first_attach = fail_first_attach.clone();
                let list_detached = list_detached.clone();
                std::thread::spawn(move || {
                    while let Ok(Some((header, _))) = read_frame(&mut stream) {
                        let Ok(env) = decode::<Envelope>(&header) else {
                            break;
                        };
                        let reply = match env.request {
                            Request::Hello { .. } => HostFrame::Reply {
                                id: env.id,
                                ok: Some(serde_json::json!({
                                    "protocol": PROTOCOL,
                                    "build": crate::updates::CURRENT_VERSION,
                                    "pid": std::process::id(),
                                    "sessions": 2
                                })),
                                error: None,
                            },
                            Request::List => {
                                let detached = list_detached.load(Ordering::Acquire);
                                HostFrame::Reply {
                                    id: env.id,
                                    ok: Some(serde_json::json!([
                                        {
                                            "id": "term-live",
                                            "shell": "/bin/sh",
                                            "cwd": "/",
                                            "repo": "/",
                                            "launcher": null,
                                            "run_id": null,
                                            "detached": detached,
                                            "ending": false,
                                            "parent_session_id": null,
                                            "title": null,
                                            "quiet_ms": null,
                                            "protected": false
                                        },
                                        {
                                            "id": "term-parked",
                                            "shell": "/bin/sh",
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
                                        }
                                    ])),
                                    error: None,
                                }
                            }
                            Request::Receipts => HostFrame::Reply {
                                id: env.id,
                                ok: Some(serde_json::json!([])),
                                error: None,
                            },
                            Request::Size { .. } => {
                                size_calls.fetch_add(1, Ordering::AcqRel);
                                HostFrame::Reply {
                                    id: env.id,
                                    ok: Some(serde_json::json!([24, 80])),
                                    error: None,
                                }
                            }
                            Request::Attach {
                                session,
                                rows,
                                cols,
                            } => {
                                attach_calls
                                    .lock()
                                    .unwrap()
                                    .push((session.clone(), rows, cols));
                                if fail_first_attach.swap(false, Ordering::AcqRel) {
                                    HostFrame::Reply {
                                        id: env.id,
                                        ok: None,
                                        error: Some("transient attach failure".into()),
                                    }
                                } else {
                                    HostFrame::Reply {
                                        id: env.id,
                                        ok: Some(serde_json::json!({
                                            "id": session,
                                            "shell": "/bin/sh",
                                            "cwd": "/"
                                        })),
                                        error: None,
                                    }
                                }
                            }
                            _ => HostFrame::Reply {
                                id: env.id,
                                ok: Some(serde_json::Value::Null),
                                error: None,
                            },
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
    bind_and_serve(
        &socket,
        &gen1_stop,
        &writers,
        &size_calls,
        &attach_calls,
        &fail_first_attach,
        &list_detached,
    );

    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let reattach_events: Arc<Mutex<Vec<String>>> = Arc::default();
    let loss_events: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let reattach_events = reattach_events.clone();
        app.listen("terminal-reattach", move |event| {
            if let Ok(payload) =
                serde_json::from_str::<crate::terminal::TerminalReattachPayload>(event.payload())
            {
                reattach_events.lock().unwrap().push(payload.id);
            }
        });
    }
    {
        let loss_events = loss_events.clone();
        app.listen("terminal-loss", move |event| {
            loss_events.lock().unwrap().push(event.payload().to_owned());
        });
    }

    let sessions = crate::terminal::TerminalSessions::with_host(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    sessions.bind_app(app.handle());
    sessions.connect_host().unwrap();

    // Mark "term-live" as viewed (simulating an open tab); leave "term-parked" unviewed.
    {
        let mut proxies = lock(&sessions.host.inner.proxies);
        proxies.get_mut("term-live").unwrap().viewed = true;
    }

    // Drop the host connection, then bring it back with both sessions reported detached: true.
    gen1_stop.store(true, Ordering::Release);
    let _ = std::fs::remove_file(&socket);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
    list_detached.store(true, Ordering::Release);
    bind_and_serve(
        &socket,
        &stop,
        &writers,
        &size_calls,
        &attach_calls,
        &fail_first_attach,
        &list_detached,
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if sessions.host.is_awaiting_reattach("term-live")
            && !reattach_events.lock().unwrap().is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(
        sessions.host.is_awaiting_reattach("term-live"),
        "previously viewed detached proxy must be marked awaiting_reattach"
    );
    assert!(
        !sessions.host.is_awaiting_reattach("term-parked"),
        "parked/unviewed detached proxy must not be marked awaiting_reattach"
    );
    assert_eq!(
        *reattach_events.lock().unwrap(),
        vec!["term-live".to_string()],
        "reattach signal must be emitted only for previously viewed sessions"
    );
    assert!(
        loss_events.lock().unwrap().is_empty(),
        "adopt must not emit a premature terminal-loss warning before attach succeeds"
    );
    assert_eq!(
        size_calls.load(Ordering::Acquire),
        0,
        "adopt must not issue a Request::Size RPC"
    );
    assert!(
        attach_calls.lock().unwrap().is_empty(),
        "adopt must not silently issue Request::Attach from Rust"
    );

    // First attach fails transiently: proxy must remain awaiting_reattach.
    let err = sessions
        .host
        .attach("term-live", 42, 132, nowhere())
        .unwrap_err();
    assert!(err.contains("transient attach failure"), "got: {err}");
    assert!(
        sessions.host.is_awaiting_reattach("term-live"),
        "failed attach must preserve awaiting_reattach for retry/manual recovery"
    );

    // Retry attach succeeds at live caller dimensions (42x132) without any Request::Size RPC.
    let spawned = sessions
        .host
        .attach("term-live", 42, 132, nowhere())
        .expect("retry attach should succeed");
    assert_eq!(spawned.id, "term-live");
    assert!(
        !sessions.host.is_awaiting_reattach("term-live"),
        "successful attach must clear awaiting_reattach"
    );
    assert_eq!(
        *attach_calls.lock().unwrap(),
        vec![
            ("term-live".to_string(), 42, 132),
            ("term-live".to_string(), 42, 132),
        ]
    );
    assert_eq!(size_calls.load(Ordering::Acquire), 0);

    stop.store(true, Ordering::Release);
}
