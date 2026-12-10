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
}

impl SessionEvents for RecordingEvents {
    fn loss(&self, payload: TerminalLossPayload) {
        self.losses.lock().unwrap().push(payload);
    }
    fn notice(&self, _notice: crate::alerts::Notice) {}
    fn scan_drops(&self, _dropped: u64) {}
    fn exit(&self, _ended: SessionEnded) {}
}

#[derive(Debug, PartialEq, Eq)]
enum SinkRecord {
    Reset,
    Bytes(Vec<u8>),
    End,
}

fn recording_sink() -> (OutputSink, Arc<Mutex<Vec<SinkRecord>>>) {
    let log: Arc<Mutex<Vec<SinkRecord>>> = Arc::default();
    let into = log.clone();
    let sink = OutputSink::from_host_fn(move |_, frame| {
        let rec = match frame {
            crate::terminal::sink::HostSinkFrame::Bytes { data, .. } => {
                SinkRecord::Bytes(data.to_vec())
            }
            crate::terminal::sink::HostSinkFrame::Reset => SinkRecord::Reset,
            crate::terminal::sink::HostSinkFrame::End => SinkRecord::End,
        };
        into.lock().unwrap().push(rec);
        Ok(())
    });
    (sink, log)
}

fn detached_listing(id: &str) -> serde_json::Value {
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
}

/// Starts a scripted mock host on `socket_path` serving `protocol` with
/// `sessions_in_hello` and custom request handling.
fn spawn_scripted_host<F>(
    socket_path: PathBuf,
    protocol: u32,
    sessions_in_hello: usize,
    handler: F,
) -> (Arc<AtomicBool>, Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>)
where
    F: Fn(&Envelope, &Arc<Mutex<UnixStream>>) -> Option<Result<serde_json::Value, String>>
        + Send
        + Sync
        + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();
    let listener = UnixListener::bind(&socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_bg = stop.clone();
    let writers_bg = writers.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
            writers_bg.lock().unwrap().push(writer.clone());
            let handler = handler.clone();
            std::thread::spawn(move || {
                while let Ok(Some((header, _))) = read_frame(&mut stream) {
                    let Ok(env) = decode::<Envelope>(&header) else {
                        break;
                    };
                    let result = if let Some(custom) = handler(&env, &writer) {
                        custom
                    } else {
                        match env.request {
                            Request::Hello { .. } => Ok(serde_json::json!({
                                "protocol": protocol,
                                "build": crate::updates::CURRENT_VERSION,
                                "pid": std::process::id(),
                                "sessions": sessions_in_hello
                            })),
                            Request::Receipts => Ok(serde_json::json!([])),
                            Request::OrchestrationSnapshot => Ok(serde_json::json!([])),
                            Request::Ack { .. } | Request::Limit { .. } | Request::Stall { .. } => {
                                Ok(serde_json::Value::Null)
                            }
                            _ => Ok(serde_json::Value::Null),
                        }
                    };
                    let reply = match result {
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
    (stop, writers)
}

#[test]
fn delta_resume_streams_only_unseen_bytes_without_reset_or_size_rpc() {
    let dir = tempfile::Builder::new()
        .prefix("wr-delta")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));

    let size_calls = Arc::new(AtomicUsize::new(0));
    let seen_since = Arc::new(Mutex::new(Vec::<Option<u64>>::new()));
    let size_calls_h = size_calls.clone();
    let seen_since_h = seen_since.clone();

    let (stop, writers) = spawn_scripted_host(socket.clone(), PROTOCOL, 1, move |env, writer| {
        match &env.request {
            Request::List => Some(Ok(serde_json::json!([detached_listing("term-delta")]))),
            Request::Size { .. } => {
                size_calls_h.fetch_add(1, Ordering::AcqRel);
                Some(Ok(serde_json::json!([24, 80])))
            }
            Request::Reattach {
                session,
                rows,
                cols,
                since_offset,
            } => {
                assert_eq!(rows, &None, "delta reattach must omit rows");
                assert_eq!(cols, &None, "delta reattach must omit cols");
                seen_since_h.lock().unwrap().push(*since_offset);
                // Stream only the unseen delta (no HostFrame::Reset).
                let delta = b"missed-delta\n";
                let new_offset = since_offset.unwrap_or(0) + delta.len() as u64;
                let frame = HostFrame::Output {
                    session: session.clone(),
                    end_offset: Some(new_offset),
                };
                write_frame(&mut *writer.lock().unwrap(), &frame, delta).unwrap();
                Some(Ok(serde_json::json!({
                    "id": session,
                    "shell": "sh",
                    "cwd": "/"
                })))
            }
            _ => None,
        }
    });

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    let events = Arc::new(RecordingEvents::default());
    client.set_events(events.clone());

    let (sink, log) = recording_sink();
    // Seed a viewed proxy that already received 10 bytes ("initial-0\n").
    {
        let mut proxy = Proxy::new(sink, None, None, true, false);
        proxy.last_offset = Some(10);
        lock(&client.inner.proxies).insert("term-delta".into(), proxy);
    }

    // Connecting adopts the detached session and runs Inner::reattach.
    client.connect().unwrap();

    assert_eq!(
        size_calls.load(Ordering::Acquire),
        0,
        "protocol-7 reattach must not issue Request::Size"
    );
    assert_eq!(*seen_since.lock().unwrap(), vec![Some(10)]);
    assert!(
        events.losses.lock().unwrap().is_empty(),
        "seamless delta resume must not emit spurious loss notices"
    );
    assert_eq!(
        *log.lock().unwrap(),
        vec![SinkRecord::Bytes(b"missed-delta\n".to_vec())],
        "only the unseen delta bytes must be delivered, with no Reset marker"
    );
    assert_eq!(
        lock(&client.inner.proxies)
            .get("term-delta")
            .and_then(|p| p.last_offset),
        Some(23),
        "proxy.last_offset must advance to the delivered delta end_offset"
    );

    stop.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
}

#[test]
fn ring_wrap_emits_ordered_reset_fence_before_full_ring_replay() {
    let dir = tempfile::Builder::new()
        .prefix("wr-wrap")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));

    let (stop, writers) = spawn_scripted_host(socket.clone(), PROTOCOL, 1, move |env, writer| {
        match &env.request {
            Request::List => Some(Ok(serde_json::json!([detached_listing("term-wrap")]))),
            Request::Reattach {
                session,
                since_offset,
                ..
            } => {
                assert_eq!(*since_offset, Some(128));
                // Simulate ring wrap: emit Loss + Reset fence + full-ring replay.
                let loss = HostFrame::Loss {
                    loss: TerminalLossPayload {
                        id: session.clone(),
                        message: crate::terminal::ring::lost_notice(64 * 1024),
                    },
                };
                write_frame(&mut *writer.lock().unwrap(), &loss, &[]).unwrap();
                let reset = HostFrame::Reset {
                    session: session.clone(),
                };
                write_frame(&mut *writer.lock().unwrap(), &reset, &[]).unwrap();
                let replay = b"fresh-full-ring\n";
                let out = HostFrame::Output {
                    session: session.clone(),
                    end_offset: Some(600_000),
                };
                write_frame(&mut *writer.lock().unwrap(), &out, replay).unwrap();
                Some(Ok(serde_json::json!({
                    "id": session,
                    "shell": "sh",
                    "cwd": "/"
                })))
            }
            _ => None,
        }
    });

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    let events = Arc::new(RecordingEvents::default());
    client.set_events(events.clone());

    let (sink, log) = recording_sink();
    {
        let mut proxy = Proxy::new(sink, None, None, true, false);
        proxy.last_offset = Some(128);
        lock(&client.inner.proxies).insert("term-wrap".into(), proxy);
    }

    client.connect().unwrap();

    assert_eq!(
        *log.lock().unwrap(),
        vec![
            SinkRecord::Reset,
            SinkRecord::Bytes(b"fresh-full-ring\n".to_vec()),
        ],
        "Reset fence must arrive strictly before full-ring replay bytes"
    );
    assert!(
        !events.losses.lock().unwrap().is_empty(),
        "ring wrap must surface loss notice"
    );
    assert_eq!(
        lock(&client.inner.proxies)
            .get("term-wrap")
            .and_then(|p| p.last_offset),
        Some(600_000)
    );

    stop.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
}

#[test]
fn delta_resume_preserves_split_ansi_escape_and_utf8_sequences() {
    // Split a CSI color sequence ("\x1b[31m") and a 2-byte UTF-8 sequence ("é" = 0xC3 0xA9)
    // right across the disconnect boundary.
    let part1: &[u8] = b"pre \x1b[3";
    let part2: &[u8] = b"1mred\x1b[0m caf\xc3";
    let part3: &[u8] = b"\xa9\n";

    let mut ring = crate::terminal::ring::Ring::with_capacity(4096);
    ring.push(part1);
    let seen1 = ring.written();
    ring.detached();
    ring.push(part2);
    let replay1 = ring.attached_since(Some(seen1));
    assert!(!replay1.needs_reset);
    assert_eq!(replay1.bytes, part2);

    let seen2 = replay1.end_offset;
    ring.detached();
    ring.push(part3);
    let replay2 = ring.attached_since(Some(seen2));
    assert!(!replay2.needs_reset);
    assert_eq!(replay2.bytes, part3);

    // Feed part1 + delta1 + delta2 into vt100::Parser without any CAN or reset
    // and verify the rendered screen matches the unbroken stream identically.
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(24).unwrap(),
        std::num::NonZeroU16::new(80).unwrap(),
        100,
    );
    parser.process(part1);
    parser.process(&replay1.bytes);
    parser.process(&replay2.bytes);
    let contents = parser.screen().contents();
    assert!(
        contents.contains("pre red café"),
        "split ANSI and UTF-8 sequences must stitch cleanly across delta resume: {contents:?}"
    );
}

#[test]
fn failed_reattach_preserves_viewed_and_surfaces_loss_warning() {
    let dir = tempfile::Builder::new()
        .prefix("wr-fail")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));

    let (stop, writers) =
        spawn_scripted_host(socket.clone(), PROTOCOL, 1, move |env, _| {
            match &env.request {
                Request::List => Some(Ok(serde_json::json!([detached_listing("term-fail")]))),
                Request::Reattach { .. } => Some(Err("simulated host reattach failure".into())),
                _ => None,
            }
        });

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    let events = Arc::new(RecordingEvents::default());
    client.set_events(events.clone());

    let (sink, _log) = recording_sink();
    {
        let mut proxy = Proxy::new(sink, None, None, true, false);
        proxy.last_offset = Some(42);
        lock(&client.inner.proxies).insert("term-fail".into(), proxy);
    }

    client.connect().unwrap();

    assert!(
        client.is_attached("term-fail"),
        "failed reattach must preserve proxy.viewed so the session stays eligible for retry"
    );
    let losses = events.losses.lock().unwrap();
    assert_eq!(
        losses.len(),
        1,
        "failed reattach must surface a loss banner"
    );
    assert_eq!(losses[0].id, "term-fail");
    assert!(
        losses[0]
            .message
            .contains("simulated host reattach failure"),
        "loss banner should include the host error: {:?}",
        losses[0].message
    );

    stop.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
}

#[test]
fn protocol_6_fallback_adopts_live_v6_host_without_stranding_sessions() {
    let dir = tempfile::Builder::new()
        .prefix("wr-v6")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let v6_socket = dir
        .path()
        .join(super::super::socket_name(super::proto::PROTOCOL_V6));

    let (stop, writers) = spawn_scripted_host(
        v6_socket.clone(),
        super::proto::PROTOCOL_V6,
        1,
        move |env, _| match &env.request {
            Request::List => Some(Ok(serde_json::json!([detached_listing("term-v6")]))),
            _ => None,
        },
    );

    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });

    client.connect().unwrap();
    assert_eq!(
        client.holds_session("term-v6"),
        Some(true),
        "protocol-7 client must adopt live sessions from a running protocol-6 host"
    );
    assert!(
        client
            .trouble()
            .iter()
            .any(|t| t.contains("protocol 6") && t.contains("compatibility mode")),
        "client should record a non-fatal compatibility notice: {:?}",
        client.trouble()
    );

    stop.store(true, Ordering::Release);
    for w in writers.lock().unwrap().drain(..) {
        let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
}
