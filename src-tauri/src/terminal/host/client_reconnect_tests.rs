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
