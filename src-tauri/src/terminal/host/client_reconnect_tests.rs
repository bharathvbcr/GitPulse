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
                                Request::Hello { .. } | Request::HelloPeer { .. } => {
                                    serde_json::json!({
                                        "protocol": PROTOCOL,
                                        "build": crate::updates::CURRENT_VERSION,
                                        "pid": std::process::id(),
                                        "sessions": 1
                                    })
                                }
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
fn reconnect_slow_interval_records_trouble_recovers_and_clears_trouble() {
    assert_eq!(RECONNECT_SLOW_INTERVAL, Duration::from_secs(30));
    let jittered = jittered_reconnect_delay(RECONNECT_SLOW_INTERVAL, RECONNECT_DELAYS.len());
    assert!(
        jittered >= Duration::from_secs(24) && jittered <= Duration::from_secs(36),
        "expected 30s +/-20% slow reconnect jitter, got {jittered:?}"
    );

    let dir = tempfile::Builder::new()
        .prefix("rs")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>> = Arc::default();

    let bind_and_serve =
        |socket_path: &std::path::Path,
         stop: &Arc<AtomicBool>,
         writers: &Arc<Mutex<Vec<Arc<Mutex<UnixStream>>>>>| {
            let listener = UnixListener::bind(socket_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = stop.clone();
            let writers = writers.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                    writers.lock().unwrap().push(writer.clone());
                    std::thread::spawn(move || {
                        while let Ok(Some((header, _))) = read_frame(&mut stream) {
                            let Ok(env) = decode::<Envelope>(&header) else {
                                break;
                            };
                            let ok = match env.request {
                                Request::Hello { .. } | Request::HelloPeer { .. } => {
                                    serde_json::json!({
                                        "protocol": PROTOCOL,
                                        "build": crate::updates::CURRENT_VERSION,
                                        "pid": std::process::id(),
                                        "sessions": 1
                                    })
                                }
                                Request::List => serde_json::json!([{
                                    "id": "term-slow",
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

    let client = HostClient::for_unit_test_with_shared_state(
        HostConfig {
            dir: dir.path().to_path_buf(),
            binary: Some("/nonexistent/waylode-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        },
        Default::default(),
        Default::default(),
        |_| Err("host still offline".into()),
    );

    // Exhaust fast delays immediately and enter the slow-interval polling loop.
    let inner = client.inner.clone();
    let reconnect_thread = std::thread::spawn(move || {
        let fast = [Duration::ZERO, Duration::ZERO];
        inner.reconnect_with_slow_interval(&fast, true, Duration::from_millis(150));
    });

    // Wait until the slow loop records RECONNECT_TROUBLE.
    let trouble_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < trouble_deadline {
        if client.trouble().iter().any(|t| t == RECONNECT_TROUBLE) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        client.trouble().iter().any(|t| t == RECONNECT_TROUBLE),
        "expected RECONNECT_TROUBLE after fast delays exhausted, got: {:?}",
        client.trouble()
    );

    // Bring the host back online; the slow loop should reconnect, adopt, and
    // clear RECONNECT_TROUBLE.
    bind_and_serve(&socket, &stop, &writers);
    reconnect_thread.join().unwrap();

    assert_eq!(client.holds_session("term-slow"), Some(true));
    assert!(
        !client.trouble().iter().any(|t| t == RECONNECT_TROUBLE),
        "RECONNECT_TROUBLE must be cleared after recovery, got: {:?}",
        client.trouble()
    );
    stop.store(true, Ordering::Release);
}

#[test]
fn reconnect_slow_loop_exits_promptly_when_leaving() {
    let dir = tempfile::Builder::new()
        .prefix("rl")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let client = HostClient::for_unit_test_with_shared_state(
        HostConfig {
            dir: dir.path().to_path_buf(),
            binary: Some("/nonexistent/waylode-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        },
        Default::default(),
        Default::default(),
        |_| Err("host offline".into()),
    );
    let inner = client.inner.clone();
    let handle = std::thread::spawn(move || {
        inner.reconnect_with_slow_interval(&[Duration::ZERO], true, RECONNECT_SLOW_INTERVAL);
    });

    let trouble_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < trouble_deadline {
        if client.trouble().iter().any(|t| t == RECONNECT_TROUBLE) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(client.trouble().iter().any(|t| t == RECONNECT_TROUBLE));

    let started = Instant::now();
    client.inner.leaving.store(true, Ordering::Release);
    handle.join().unwrap();
    assert!(
        started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
        "slow reconnect loop should exit promptly when leaving, took {:?}",
        started.elapsed()
    );
}
