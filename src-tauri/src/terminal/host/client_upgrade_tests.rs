//! Upgrade-path cases for `client.rs`: a mock protocol-v4 host that answers Hello
//! and Retire, and the legacy-directory probe. A separate file so the raw thread
//! scan in `tests/supervised_threads.rs` sees it as test-only code.

use super::*;
use std::io::BufReader;
use std::os::unix::net::UnixListener;

/// Serves a single protocol-v4 socket that answers Hello (with configurable
/// build & session count) and Retire (exiting when sessions == 0).
fn spawn_mock_host(
    socket_path: PathBuf,
    build: &'static str,
    sessions: usize,
    retired_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(&socket_path).expect("bind mock socket");
    std::thread::spawn(move || {
        let mut served_connections = 0usize;
        while let Ok((stream, _)) = listener.accept() {
            served_connections += 1;
            if served_connections > 6 {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut should_exit = false;
            while let Ok(Some((header, _))) = proto::read_frame(&mut reader) {
                let env: Envelope = match proto::decode(&header) {
                    Ok(e) => e,
                    Err(_) => break,
                };
                let reply = match env.request {
                    Request::Hello { .. } => HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(Hello {
                                protocol: PROTOCOL,
                                build: build.to_owned(),
                                pid: std::process::id(),
                                sessions,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    },
                    Request::Retire => {
                        let retired = sessions == 0;
                        if retired {
                            retired_flag.store(true, Ordering::Release);
                            should_exit = true;
                        }
                        HostFrame::Reply {
                            id: env.id,
                            ok: Some(serde_json::to_value(Retired { retired, sessions }).unwrap()),
                            error: None,
                        }
                    }
                    Request::List => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!([])),
                        error: None,
                    },
                    Request::Receipts => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!([])),
                        error: None,
                    },
                    _ => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    },
                };
                if proto::write_frame(&mut writer, &reply, &[]).is_err() {
                    break;
                }
                if should_exit {
                    break;
                }
            }
            if should_exit {
                let _ = std::fs::remove_file(&socket_path);
                break;
            }
        }
    })
}

#[test]
fn try_retire_idle_socket_retires_empty_host_and_leaves_busy_host_running() {
    let dir = tempfile::tempdir().unwrap();

    let idle_sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let idle_retired = Arc::new(AtomicBool::new(false));
    let handle = spawn_mock_host(idle_sock.clone(), "0.9.0", 0, idle_retired.clone());
    assert!(try_retire_idle_socket(&idle_sock));
    handle.join().unwrap();
    assert!(idle_retired.load(Ordering::Acquire));

    let busy_sock = dir.path().join("ptyd-v99.sock");
    let busy_retired = Arc::new(AtomicBool::new(false));
    let _busy = spawn_mock_host(busy_sock.clone(), "0.9.0", 2, busy_retired.clone());
    assert!(!try_retire_idle_socket(&busy_sock));
    assert!(!busy_retired.load(Ordering::Acquire));
}

#[test]
fn legacy_discover_all_includes_same_protocol_sockets_in_legacy_profile_dir() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let _handle = spawn_mock_host(sock.clone(), "1.4.0", 1, retired);

    let scan = super::super::legacy::discover_all(dir.path());
    assert_eq!(scan.hosts.len(), 1);
    assert_eq!(scan.hosts[0].protocol, PROTOCOL);
    assert_eq!(scan.hosts[0].socket, sock);
    assert!(matches!(
        scan.hosts[0].status,
        super::super::legacy::LegacyStatus::Listed { .. }
    ));
}

/// Retiring a modern daemon whose teardown holds the lock for a slow flush
/// completes via control-stream EOF handoff: by the time
/// `try_retire_idle_socket` returns, the socket is gone and `ptyd-v6.lock` is
/// free, so a replacement daemon starts immediately without `exit_code::OCCUPIED`.
#[test]
fn retire_slow_flush_completes_via_eof_handoff_without_occupied() {
    let dir = tempfile::Builder::new()
        .prefix("ut")
        .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let lock_file = super::super::lock_name(PROTOCOL);

    // Start a real `serve_for_unit_test` host that holds `ptyd-v6.lock` and
    // keeps the `Retire` connection open until transcripts.shutdown(), socket
    // unlink, listener drop, and lock drop finish.
    let cfg = super::super::server::ServeConfig {
        dir: dir.path().to_path_buf(),
        idle_exit: Duration::from_secs(60),
        detached_shell_ttl: super::super::server::DEFAULT_DETACHED_SHELL_TTL,
        wakeups: None,
    };
    let (done_tx, done_rx) = mpsc::channel();
    let first_handle = std::thread::spawn(move || {
        let _ = done_tx.send(super::super::server::serve_for_unit_test(
            cfg,
            crate::terminal::Engine::default(),
        ));
    });
    let bound_by = Instant::now() + Duration::from_secs(10);
    while !socket.exists() && Instant::now() < bound_by {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(socket.exists(), "initial host never bound its socket");

    // Confirm the lock is currently held.
    assert!(
        matches!(
            crate::daemon_lock::running_named(dir.path(), &lock_file),
            Ok(Some(_))
        ),
        "initial host should hold ptyd-v6.lock"
    );

    // Retire via EOF handoff.
    assert!(try_retire_idle_socket(&socket));

    // Immediately upon return, the lock MUST already be free — no OCCUPIED!
    assert!(
        matches!(
            crate::daemon_lock::running_named(dir.path(), &lock_file),
            Ok(None)
        ),
        "lock must be free as soon as EOF handoff completes"
    );
    let replacement_lock =
        crate::daemon_lock::acquire_named_within(dir.path(), &lock_file, "9.9.9", Duration::ZERO);
    assert!(
        matches!(replacement_lock, crate::daemon_lock::Acquire::Held(_)),
        "replacement daemon must acquire lock immediately without OCCUPIED: {replacement_lock:?}"
    );
    drop(replacement_lock);

    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        super::super::server::exit_code::IDLE
    );
    first_handle.join().unwrap();
}

/// Retiring a legacy daemon that closes the `Retire` stream immediately after
/// replying (while still flushing transcripts and holding `ptyd-v6.lock` for
/// 250 ms) still succeeds via the bounded lock-free fallback.
#[test]
fn retire_legacy_daemon_waits_for_lock_release_fallback() {
    let dir = tempfile::Builder::new()
        .prefix("ut")
        .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
        .unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let lock_file = super::super::lock_name(PROTOCOL);

    let held_lock = match crate::daemon_lock::acquire_named(dir.path(), &lock_file, "0.9.0") {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        other => panic!("could not acquire legacy test lock: {other:?}"),
    };
    let listener = UnixListener::bind(&socket).expect("bind legacy mock socket");
    let sock_for_thread = socket.clone();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            if let Ok(Some((header, _))) = proto::read_frame(&mut reader) {
                let env: Envelope = proto::decode(&header).unwrap();
                assert!(matches!(env.request, Request::Retire));
                let reply = HostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Retired {
                            retired: true,
                            sessions: 0,
                        })
                        .unwrap(),
                    ),
                    error: None,
                };
                let _ = proto::write_frame(&mut stream, &reply, &[]);
            }
            // Legacy daemon closes the control stream and listener IMMEDIATELY
            // while still flushing transcripts and holding `ptyd-v6.lock`!
            drop(reader);
            drop(stream);
            drop(listener);
            let _ = std::fs::remove_file(&sock_for_thread);
            std::thread::sleep(Duration::from_millis(250));
            drop(held_lock);
        }
    });

    let started = Instant::now();
    assert!(try_retire_idle_socket(&socket));
    let elapsed = started.elapsed();

    assert!(
        elapsed >= Duration::from_millis(200),
        "fallback must wait for legacy lock release before returning (elapsed {elapsed:?})"
    );
    assert!(
        matches!(
            crate::daemon_lock::running_named(dir.path(), &lock_file),
            Ok(None)
        ),
        "legacy lock must be released when try_retire_idle_socket returns"
    );
    handle.join().unwrap();
}
