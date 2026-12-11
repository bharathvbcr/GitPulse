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

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClientEvent {
    Loss(TerminalLossPayload),
    Output(Vec<u8>),
}

struct RecordingClientEvents {
    events: Arc<Mutex<Vec<ClientEvent>>>,
}

impl SessionEvents for RecordingClientEvents {
    fn loss(&self, payload: TerminalLossPayload) {
        self.events.lock().unwrap().push(ClientEvent::Loss(payload));
    }
    fn notice(&self, _notice: crate::alerts::Notice) {}
    fn scan_drops(&self, _dropped: u64) {}
    fn exit(&self, _ended: SessionEnded) {}
}

fn mock_reattach_listing(session_id: &str, detached: bool) -> serde_json::Value {
    serde_json::json!([{
        "id": session_id,
        "shell": "sh",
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
    }])
}

fn mock_reattach_reply(session_id: &str, rows: u16, cols: u16) -> serde_json::Value {
    serde_json::to_value(proto::ReattachReply {
        spawned: TerminalSpawned {
            id: session_id.to_owned(),
            shell: "sh".into(),
            cwd: "/".into(),
            isolation: None,
        },
        rows,
        cols,
    })
    .unwrap()
}

/// Runs a mock protocol host for reattach reconnect tests. `fail_reattach_count`
/// fails that many `Request::Reattach` calls before succeeding (pass
/// `usize::MAX` to fail all attempts).
fn spawn_reattach_mock_host(
    socket_path: &std::path::Path,
    stop: &Arc<AtomicBool>,
    session_id: &'static str,
    detached: bool,
    fail_reattach_count: usize,
    seen_ops: Arc<Mutex<Vec<&'static str>>>,
    reattach_attempts: Arc<AtomicUsize>,
    writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>,
) {
    let listener = UnixListener::bind(socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = stop.clone();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
            writers.lock().unwrap().push(writer.clone());
            let seen_ops = seen_ops.clone();
            let reattach_attempts = reattach_attempts.clone();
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
                                "sessions": 1
                            })),
                            error: None,
                        },
                        Request::List => {
                            seen_ops.lock().unwrap().push("list");
                            HostFrame::Reply {
                                id: env.id,
                                ok: Some(mock_reattach_listing(session_id, detached)),
                                error: None,
                            }
                        }
                        Request::Receipts => HostFrame::Reply {
                            id: env.id,
                            ok: Some(serde_json::json!([])),
                            error: None,
                        },
                        Request::Size { .. } => {
                            seen_ops.lock().unwrap().push("size");
                            HostFrame::Reply {
                                id: env.id,
                                ok: Some(serde_json::json!([24, 80])),
                                error: None,
                            }
                        }
                        Request::Attach { .. } => {
                            seen_ops.lock().unwrap().push("attach");
                            HostFrame::Reply {
                                id: env.id,
                                ok: Some(serde_json::json!({
                                    "id": session_id,
                                    "shell": "sh",
                                    "cwd": "/"
                                })),
                                error: None,
                            }
                        }
                        Request::Reattach { ref session } => {
                            seen_ops.lock().unwrap().push("reattach");
                            let attempt = reattach_attempts.fetch_add(1, Ordering::AcqRel);
                            if attempt < fail_reattach_count {
                                HostFrame::Reply {
                                    id: env.id,
                                    ok: None,
                                    error: Some(format!("transient reattach failure #{attempt}")),
                                }
                            } else {
                                let mut w = writer.lock().unwrap();
                                // Strictly ordered on the wire: screen_reset -> RIS output -> Reply.
                                let reset = HostFrame::Loss {
                                    loss: TerminalLossPayload::screen_reset(session),
                                };
                                if write_frame(&mut *w, &reset, &[]).is_err() {
                                    break;
                                }
                                let output = HostFrame::Output {
                                    session: session.clone(),
                                };
                                if write_frame(&mut *w, &output, b"\x1bcREATTACHED$ ").is_err() {
                                    break;
                                }
                                let reply = HostFrame::Reply {
                                    id: env.id,
                                    ok: Some(mock_reattach_reply(session, 30, 100)),
                                    error: None,
                                };
                                if write_frame(&mut *w, &reply, &[]).is_err() {
                                    break;
                                }
                                continue;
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
}

fn setup_viewed_host_client(
    dir: &tempfile::TempDir,
    session_id: &'static str,
) -> (
    HostClient,
    Arc<Mutex<Vec<ClientEvent>>>,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>,
) {
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let gen1_stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let initial_ops = Arc::new(Mutex::new(Vec::new()));
    let initial_attempts = Arc::new(AtomicUsize::new(0));
    spawn_reattach_mock_host(
        &socket,
        &gen1_stop,
        session_id,
        true,
        0,
        initial_ops,
        initial_attempts,
        writers.clone(),
    );

    let events = Arc::new(Mutex::new(Vec::new()));
    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(Arc::new(RecordingClientEvents {
        events: events.clone(),
    }));
    client.connect().unwrap();

    // Attach a view so `proxy.viewed == true` with a recording output sink.
    let output_events = events.clone();
    let sink = OutputSink::from_fn(move |_, bytes| {
        if let Some(bytes) = bytes {
            output_events
                .lock()
                .unwrap()
                .push(ClientEvent::Output(bytes.to_vec()));
        }
        Ok(())
    });
    client.attach(session_id, 24, 80, sink).unwrap();
    assert!(client.is_attached(session_id));
    events.lock().unwrap().clear();

    (client, events, gen1_stop, writers)
}

#[test]
fn detached_reconnect_uses_atomic_reattach_with_screen_reset_before_ris_and_notice() {
    let dir = tempfile::Builder::new()
        .prefix("wra")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let (client, events, gen1_stop, writers) = setup_viewed_host_client(&dir, "term-reattach");

    // Simulate host socket drop and recovery with `detached: true`.
    gen1_stop.store(true, Ordering::Release);
    let _ = std::fs::remove_file(&socket);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    let gen2_stop = Arc::new(AtomicBool::new(false));
    let reconnect_ops = Arc::new(Mutex::new(Vec::new()));
    let reattach_attempts = Arc::new(AtomicUsize::new(0));
    spawn_reattach_mock_host(
        &socket,
        &gen2_stop,
        "term-reattach",
        true,
        0,
        reconnect_ops.clone(),
        reattach_attempts.clone(),
        writers,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if client.is_attached("term-reattach")
            && events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_NOTICE))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let ops = reconnect_ops.lock().unwrap().clone();
    let recorded = events.lock().unwrap().clone();
    gen2_stop.store(true, Ordering::Release);

    assert!(client.is_attached("term-reattach"));
    assert_eq!(reattach_attempts.load(Ordering::Acquire), 1);
    assert!(
        ops.contains(&"reattach"),
        "reconnect must send Request::Reattach: {ops:?}"
    );
    assert!(
        !ops.contains(&"size"),
        "reconnect must not send Request::Size: {ops:?}"
    );
    assert!(
        !ops.contains(&"attach"),
        "reconnect must not send Request::Attach: {ops:?}"
    );

    let reset_idx = recorded
        .iter()
        .position(|e| matches!(e, ClientEvent::Loss(p) if p.is_screen_reset()))
        .expect("screen_reset must be delivered");
    let ris_idx = recorded
        .iter()
        .position(|e| matches!(e, ClientEvent::Output(b) if b.starts_with(b"\x1bc")))
        .expect("RIS output must be delivered");
    let notice_idx = recorded
        .iter()
        .position(|e| matches!(e, ClientEvent::Loss(p) if p.kind.is_none() && p.message == REATTACH_NOTICE))
        .expect("informational reconnect notice must be delivered after reattach succeeds");
    assert!(
        reset_idx < ris_idx && ris_idx < notice_idx,
        "strict ordering required (screen_reset < RIS output < reconnect notice): {recorded:?}"
    );
}

#[test]
fn reattach_retries_with_bounded_backoff_and_recovers_without_premature_notice() {
    let dir = tempfile::Builder::new()
        .prefix("wrb")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let (client, events, gen1_stop, writers) = setup_viewed_host_client(&dir, "term-retry");

    gen1_stop.store(true, Ordering::Release);
    let _ = std::fs::remove_file(&socket);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    let gen2_stop = Arc::new(AtomicBool::new(false));
    let reconnect_ops = Arc::new(Mutex::new(Vec::new()));
    let reattach_attempts = Arc::new(AtomicUsize::new(0));
    // Fail the initial attempt and the first retry, then succeed on attempt #3.
    spawn_reattach_mock_host(
        &socket,
        &gen2_stop,
        "term-retry",
        true,
        2,
        reconnect_ops.clone(),
        reattach_attempts.clone(),
        writers,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if client.is_attached("term-retry")
            && events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_NOTICE))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let recorded = events.lock().unwrap().clone();
    gen2_stop.store(true, Ordering::Release);

    assert!(client.is_attached("term-retry"));
    assert_eq!(reattach_attempts.load(Ordering::Acquire), 3);
    assert!(
        !recorded
            .iter()
            .any(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_FAILED_NOTICE)),
        "recovery before retry exhaustion must not emit failure notice: {recorded:?}"
    );
    let notice_count = recorded
        .iter()
        .filter(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_NOTICE))
        .count();
    assert_eq!(
        notice_count, 1,
        "reconnect notice must be emitted exactly once upon success: {recorded:?}"
    );
}

#[test]
fn reattach_exhausted_retries_emits_actionable_failure_notice_and_retains_intent() {
    let dir = tempfile::Builder::new()
        .prefix("wrc")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let (client, events, gen1_stop, writers) = setup_viewed_host_client(&dir, "term-fail");

    gen1_stop.store(true, Ordering::Release);
    let _ = std::fs::remove_file(&socket);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    let gen2_stop = Arc::new(AtomicBool::new(false));
    let reconnect_ops = Arc::new(Mutex::new(Vec::new()));
    let reattach_attempts = Arc::new(AtomicUsize::new(0));
    spawn_reattach_mock_host(
        &socket,
        &gen2_stop,
        "term-fail",
        true,
        usize::MAX,
        reconnect_ops,
        reattach_attempts.clone(),
        writers,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_FAILED_NOTICE))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let recorded = events.lock().unwrap().clone();
    let intent_retained = lock(&client.inner.proxies)
        .get("term-fail")
        .is_some_and(|p| p.needs_reattach && !p.viewed);
    gen2_stop.store(true, Ordering::Release);

    assert_eq!(
        reattach_attempts.load(Ordering::Acquire),
        1 + REATTACH_RETRY_DELAYS.len(),
        "must try initial attempt plus all bounded backoff retries"
    );
    assert!(
        intent_retained,
        "failed reattach must retain needs_reattach intent on Proxy"
    );
    assert!(
        !recorded
            .iter()
            .any(|e| matches!(e, ClientEvent::Loss(p) if p.is_screen_reset() || p.message == REATTACH_NOTICE)),
        "failed reattach must not emit premature screen_reset or redraw notice: {recorded:?}"
    );
    let failure_notices = recorded
        .iter()
        .filter(|e| matches!(e, ClientEvent::Loss(p) if p.message == REATTACH_FAILED_NOTICE))
        .count();
    assert_eq!(
        failure_notices, 1,
        "must emit exactly one actionable failure notice when retries exhaust: {recorded:?}"
    );
}
