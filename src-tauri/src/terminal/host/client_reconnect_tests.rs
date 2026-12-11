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

#[derive(Default)]
struct RecordingEvents {
    losses: Mutex<Vec<TerminalLossPayload>>,
    timeline: Mutex<Vec<String>>,
}

impl RecordingEvents {
    fn snapshot_losses(&self) -> Vec<TerminalLossPayload> {
        self.losses.lock().unwrap().clone()
    }

    fn snapshot_timeline(&self) -> Vec<String> {
        self.timeline.lock().unwrap().clone()
    }

    fn push_timeline(&self, label: impl Into<String>) {
        self.timeline.lock().unwrap().push(label.into());
    }
}

impl SessionEvents for RecordingEvents {
    fn loss(&self, payload: TerminalLossPayload) {
        let tag = match payload.kind.as_deref() {
            Some(kind) => format!("loss:{}:{kind}", payload.id),
            None => format!("loss:{}:notice:{}", payload.id, payload.message),
        };
        self.timeline.lock().unwrap().push(tag);
        self.losses.lock().unwrap().push(payload);
    }

    fn notice(&self, _notice: crate::alerts::Notice) {}
    fn scan_drops(&self, _dropped: u64) {}
    fn exit(&self, _ended: SessionEnded) {}
}

fn listing_json(id: &str, detached: bool) -> serde_json::Value {
    serde_json::json!({
        "id": id,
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
    })
}

fn spawned_json(id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "shell": "sh",
        "cwd": "/"
    })
}

/// Spawns a mock protocol-current host server on `socket_path` that delegates
/// every `Request` to `handler`.
fn spawn_mock_host<F>(
    socket_path: &std::path::Path,
    stop: Arc<AtomicBool>,
    writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>,
    handler: Arc<F>,
) where
    F: Fn(Request) -> Result<serde_json::Value, String> + Send + Sync + 'static,
{
    let listener = UnixListener::bind(socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
            writers.lock().unwrap().push(writer.clone());
            let handler = handler.clone();
            std::thread::spawn(move || {
                while let Ok(Some((header, _))) = read_frame(&mut stream) {
                    let Ok(env) = decode::<Envelope>(&header) else {
                        break;
                    };
                    let reply = match handler(env.request) {
                        Ok(ok) => HostFrame::Reply {
                            id: env.id,
                            ok: Some(ok),
                            error: None,
                        },
                        Err(error) => HostFrame::Reply {
                            id: env.id,
                            ok: None,
                            error: Some(error),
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

fn wait_until_cond(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    pred()
}

#[test]
fn terminal_loss_payload_omits_kind_when_none_and_serializes_screen_reset() {
    let notice = serde_json::to_value(TerminalLossPayload::notice("t1", "redrawn")).unwrap();
    assert_eq!(
        notice,
        serde_json::json!({"id": "t1", "message": "redrawn"})
    );
    let decoded: TerminalLossPayload = serde_json::from_value(notice).unwrap();
    assert_eq!(decoded.kind, None);

    let reset = serde_json::to_value(TerminalLossPayload::screen_reset("t1")).unwrap();
    assert_eq!(
        reset,
        serde_json::json!({"id": "t1", "message": "", "kind": "screen_reset"})
    );
}

#[test]
fn reattach_emits_screen_reset_before_attach_and_redraw_notice_after() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let events = Arc::new(RecordingEvents::default());
    let reconnecting = Arc::new(AtomicBool::new(false));

    let events_for_host = events.clone();
    let reconnecting_for_host = reconnecting.clone();
    spawn_mock_host(
        &socket,
        stop.clone(),
        writers.clone(),
        Arc::new(move |req| match req {
            Request::Hello { .. } => Ok(serde_json::json!({
                "protocol": PROTOCOL,
                "build": crate::updates::CURRENT_VERSION,
                "pid": std::process::id(),
                "sessions": 1
            })),
            Request::List => Ok(serde_json::json!([listing_json("term-reattach", true)])),
            Request::Receipts | Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
            Request::Size { .. } => {
                if reconnecting_for_host.load(Ordering::Acquire) {
                    events_for_host.push_timeline("rpc:size");
                }
                Ok(serde_json::json!([24, 80]))
            }
            Request::Attach { session, .. } => {
                if reconnecting_for_host.load(Ordering::Acquire) {
                    events_for_host.push_timeline(format!("rpc:attach:{session}"));
                }
                Ok(spawned_json(&session))
            }
            _ => Ok(serde_json::Value::Null),
        }),
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(events.clone());
    client.connect().unwrap();
    client.attach("term-reattach", 24, 80, nowhere()).unwrap();
    assert!(client.is_attached("term-reattach"));

    // Drop the connection so HostClient reconnects and runs Inner::adopt with
    // detached: true on a previously viewed session.
    reconnecting.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    assert!(
        wait_until_cond(Duration::from_secs(5), || {
            events
                .snapshot_losses()
                .iter()
                .any(|l| l.id == "term-reattach" && l.kind.is_none())
        }),
        "expected redraw notice after reconnect attach; timeline={:?}",
        events.snapshot_timeline()
    );

    let timeline = events.snapshot_timeline();
    let idx_size = timeline
        .iter()
        .position(|e| e == "rpc:size")
        .expect("Request::Size must run");
    let idx_reset = timeline
        .iter()
        .position(|e| e == "loss:term-reattach:screen_reset")
        .expect("screen_reset must be emitted");
    let idx_attach = timeline
        .iter()
        .position(|e| e == "rpc:attach:term-reattach")
        .expect("Request::Attach must run");
    let idx_redraw = timeline
        .iter()
        .position(|e| e == &format!("loss:term-reattach:notice:{REATTACH_REDRAW_NOTICE}"))
        .expect("redraw notice must be emitted");

    assert!(
        idx_size < idx_reset && idx_reset < idx_attach && idx_attach < idx_redraw,
        "expected Size -> screen_reset -> Attach -> redraw notice, got {timeline:?}"
    );
    assert!(client.is_attached("term-reattach"));
    client.disconnect();
    stop.store(true, Ordering::Release);
}

#[test]
fn reattach_retries_transient_size_failure_and_recovers() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let events = Arc::new(RecordingEvents::default());
    let size_calls = Arc::new(AtomicUsize::new(0));

    let size_calls_for_host = size_calls.clone();
    spawn_mock_host(
        &socket,
        stop.clone(),
        writers.clone(),
        Arc::new(move |req| match req {
            Request::Hello { .. } => Ok(serde_json::json!({
                "protocol": PROTOCOL,
                "build": crate::updates::CURRENT_VERSION,
                "pid": std::process::id(),
                "sessions": 1
            })),
            Request::List => Ok(serde_json::json!([listing_json("term-size", true)])),
            Request::Receipts | Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
            Request::Size { .. } => {
                let n = size_calls_for_host.fetch_add(1, Ordering::AcqRel);
                if n == 0 {
                    Err("transient size timeout".into())
                } else {
                    Ok(serde_json::json!([24, 80]))
                }
            }
            Request::Attach { session, .. } => Ok(spawned_json(&session)),
            _ => Ok(serde_json::Value::Null),
        }),
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(events.clone());
    client.connect().unwrap();
    client.attach("term-size", 24, 80, nowhere()).unwrap();

    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    assert!(
        wait_until_cond(Duration::from_secs(5), || {
            events.snapshot_losses().iter().any(|l| {
                l.id == "term-size" && l.kind.is_none() && l.message == REATTACH_REDRAW_NOTICE
            })
        }),
        "expected retry recovery after transient Size error; losses={:?}",
        events.snapshot_losses()
    );
    assert!(size_calls.load(Ordering::Acquire) >= 2);
    assert!(client.is_attached("term-size"));
    let losses = events.snapshot_losses();
    assert_eq!(
        losses
            .iter()
            .filter(|l| l.kind.as_deref() == Some("screen_reset"))
            .count(),
        1,
        "screen_reset should only be emitted once Size succeeded: {losses:?}"
    );
    assert_eq!(
        losses.iter().filter(|l| l.kind.is_none()).count(),
        1,
        "exactly one redraw notice should be emitted on recovery: {losses:?}"
    );
    client.disconnect();
    stop.store(true, Ordering::Release);
}

#[test]
fn reattach_retries_transient_attach_failure_and_recovers() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let events = Arc::new(RecordingEvents::default());
    let reconnecting = Arc::new(AtomicBool::new(false));
    let reattach_attach_calls = Arc::new(AtomicUsize::new(0));

    let reconnecting_for_host = reconnecting.clone();
    let attach_calls_for_host = reattach_attach_calls.clone();
    spawn_mock_host(
        &socket,
        stop.clone(),
        writers.clone(),
        Arc::new(move |req| match req {
            Request::Hello { .. } => Ok(serde_json::json!({
                "protocol": PROTOCOL,
                "build": crate::updates::CURRENT_VERSION,
                "pid": std::process::id(),
                "sessions": 1
            })),
            Request::List => Ok(serde_json::json!([listing_json("term-attach", true)])),
            Request::Receipts | Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
            Request::Size { .. } => Ok(serde_json::json!([24, 80])),
            Request::Attach { session, .. } => {
                if reconnecting_for_host.load(Ordering::Acquire)
                    && attach_calls_for_host.fetch_add(1, Ordering::AcqRel) == 0
                {
                    Err("transient attach error".into())
                } else {
                    Ok(spawned_json(&session))
                }
            }
            _ => Ok(serde_json::Value::Null),
        }),
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(events.clone());
    client.connect().unwrap();
    client.attach("term-attach", 24, 80, nowhere()).unwrap();

    reconnecting.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    assert!(
        wait_until_cond(Duration::from_secs(5), || {
            events.snapshot_losses().iter().any(|l| {
                l.id == "term-attach" && l.kind.is_none() && l.message == REATTACH_REDRAW_NOTICE
            })
        }),
        "expected retry recovery after transient Attach error; losses={:?}",
        events.snapshot_losses()
    );
    assert!(reattach_attach_calls.load(Ordering::Acquire) >= 2);
    assert!(client.is_attached("term-attach"));
    let notices: Vec<_> = events
        .snapshot_losses()
        .into_iter()
        .filter(|l| l.kind.is_none())
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "failed Attach must not emit a premature redraw notice: {notices:?}"
    );
    assert_eq!(notices[0].message, REATTACH_REDRAW_NOTICE);
    client.disconnect();
    stop.store(true, Ordering::Release);
}

#[test]
fn reattach_exhausted_retries_emits_failure_notice_and_isolates_other_sessions() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let events = Arc::new(RecordingEvents::default());
    let reconnecting = Arc::new(AtomicBool::new(false));

    let reconnecting_for_host = reconnecting.clone();
    spawn_mock_host(
        &socket,
        stop.clone(),
        writers.clone(),
        Arc::new(move |req| match req {
            Request::Hello { .. } => Ok(serde_json::json!({
                "protocol": PROTOCOL,
                "build": crate::updates::CURRENT_VERSION,
                "pid": std::process::id(),
                "sessions": 2
            })),
            Request::List => Ok(serde_json::json!([
                listing_json("term-bad", true),
                listing_json("term-good", true),
            ])),
            Request::Receipts | Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
            Request::Size { .. } => Ok(serde_json::json!([24, 80])),
            Request::Attach { session, .. } => {
                if reconnecting_for_host.load(Ordering::Acquire) && session == "term-bad" {
                    Err("permanent attach failure".into())
                } else {
                    Ok(spawned_json(&session))
                }
            }
            _ => Ok(serde_json::Value::Null),
        }),
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(events.clone());
    client.connect().unwrap();
    client.attach("term-bad", 24, 80, nowhere()).unwrap();
    client.attach("term-good", 24, 80, nowhere()).unwrap();

    reconnecting.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    assert!(
        wait_until_cond(Duration::from_secs(6), || {
            events.snapshot_losses().iter().any(|l| {
                l.id == "term-bad" && l.kind.is_none() && l.message == REATTACH_FAILED_NOTICE
            })
        }),
        "expected failure notice after retries exhaust; losses={:?}",
        events.snapshot_losses()
    );

    let losses = events.snapshot_losses();
    let bad_notices: Vec<_> = losses
        .iter()
        .filter(|l| l.id == "term-bad" && l.kind.is_none())
        .collect();
    assert_eq!(bad_notices.len(), 1, "bad session notices: {bad_notices:?}");
    assert_eq!(bad_notices[0].message, REATTACH_FAILED_NOTICE);
    assert!(
        !bad_notices
            .iter()
            .any(|l| l.message == REATTACH_REDRAW_NOTICE),
        "failed session must never emit a false redraw warning"
    );

    let good_notices: Vec<_> = losses
        .iter()
        .filter(|l| l.id == "term-good" && l.kind.is_none())
        .collect();
    assert_eq!(
        good_notices.len(),
        1,
        "good session notices: {good_notices:?}"
    );
    assert_eq!(good_notices[0].message, REATTACH_REDRAW_NOTICE);

    assert!(!client.is_attached("term-bad"));
    assert!(client.is_attached("term-good"));
    client.disconnect();
    stop.store(true, Ordering::Release);
}

#[test]
fn reattach_retry_stops_when_session_detached() {
    let dir = tempfile::Builder::new()
        .prefix("wr")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let events = Arc::new(RecordingEvents::default());
    let size_calls = Arc::new(AtomicUsize::new(0));

    let size_calls_for_host = size_calls.clone();
    spawn_mock_host(
        &socket,
        stop.clone(),
        writers.clone(),
        Arc::new(move |req| match req {
            Request::Hello { .. } => Ok(serde_json::json!({
                "protocol": PROTOCOL,
                "build": crate::updates::CURRENT_VERSION,
                "pid": std::process::id(),
                "sessions": 1
            })),
            Request::List => Ok(serde_json::json!([listing_json("term-detach", true)])),
            Request::Receipts | Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
            Request::Size { .. } => {
                size_calls_for_host.fetch_add(1, Ordering::AcqRel);
                Err("size busy".into())
            }
            Request::Attach { session, .. } => Ok(spawned_json(&session)),
            Request::Detach { .. } => Ok(serde_json::json!(true)),
            _ => Ok(serde_json::Value::Null),
        }),
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    client.set_events(events.clone());
    client.connect().unwrap();
    client.attach("term-detach", 24, 80, nowhere()).unwrap();

    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }

    assert!(
        wait_until_cond(Duration::from_secs(4), || {
            size_calls.load(Ordering::Acquire) >= 1
        }),
        "expected initial reconnect Size attempt"
    );
    // User detaches the tab while retry is pending; retries must stop cleanly
    // without emitting a failure notice.
    let _ = client.detach("term-detach");
    std::thread::sleep(Duration::from_millis(400));
    let calls_after_detach = size_calls.load(Ordering::Acquire);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        size_calls.load(Ordering::Acquire),
        calls_after_detach,
        "retry loop must stop issuing Size calls after detach"
    );
    assert!(
        events.snapshot_losses().is_empty(),
        "detached session must not emit a failure or redraw notice: {:?}",
        events.snapshot_losses()
    );
    client.disconnect();
    stop.store(true, Ordering::Release);
}
