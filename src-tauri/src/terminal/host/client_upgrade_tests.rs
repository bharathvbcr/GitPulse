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

/// Regression test for ordered daemon retirement + lock-aware `wait_for_socket_gone`:
/// a retiring host that flushes transcripts for >80ms before unlinking its
/// socket and releasing `ptyd-v6.lock` must not cause the replacement daemon
/// to fail with `exit_code::OCCUPIED` or stall until `START_DEADLINE`.
#[test]
fn retirement_with_delayed_transcript_flush_hands_off_lock_before_replacement_starts() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let lock_file = super::super::lock_name(PROTOCOL);
    let flush_delay = Duration::from_millis(220);

    let held_lock = match crate::daemon_lock::acquire_named(dir.path(), &lock_file, "0.9.0") {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        other => panic!("initial lock failed: {other:?}"),
    };
    let listener = UnixListener::bind(&sock).expect("bind retiring host socket");
    let sock_for_old = sock.clone();
    let old_host = std::thread::spawn(move || {
        let _lock = held_lock;
        if let Ok((stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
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
                let _ = proto::write_frame(&mut writer, &reply, &[]);
            }
        }
        // Simulate transcripts.shutdown() taking longer than the old 80ms lock
        // retry window while socket + lock are still held, then unlink socket,
        // drop listener, and drop lock in the ordered retirement sequence.
        std::thread::sleep(flush_delay);
        let _ = std::fs::remove_file(&sock_for_old);
        drop(listener);
        drop(_lock);
    });

    let started = Instant::now();
    assert!(try_retire_idle_socket(&sock));
    wait_for_socket_gone(&sock);
    let waited = started.elapsed();

    assert!(
        waited >= flush_delay.saturating_sub(Duration::from_millis(30)),
        "wait_for_socket_gone returned too early ({waited:?}) before delayed flush and lock release"
    );
    assert_eq!(
        crate::daemon_lock::running_named(dir.path(), &lock_file).unwrap(),
        None,
        "ptyd-v{PROTOCOL}.lock must be free when wait_for_socket_gone returns"
    );
    old_host.join().unwrap();

    // Start the real replacement server immediately and confirm it does not
    // exit with OCCUPIED and accepts a Hello well before START_DEADLINE (5s).
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server_dir = dir.path().to_path_buf();
    let replacement = std::thread::spawn(move || {
        let code = super::super::server::serve_for_unit_test(
            super::super::server::ServeConfig {
                dir: server_dir,
                idle_exit: Duration::from_secs(5),
                wakeups: None,
            },
            crate::terminal::Engine::default(),
        );
        let _ = done_tx.send(code);
    });

    let connect_deadline = Instant::now() + Duration::from_secs(2);
    let mut connected = None;
    while Instant::now() < connect_deadline {
        if let Ok(stream) = UnixStream::connect(&sock) {
            connected = Some(stream);
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let stream = connected.expect("replacement host must bind and accept promptly");
    drop(stream);

    assert!(
        try_retire_idle_socket(&sock),
        "replacement host should retire cleanly when idle"
    );
    let exit_code = done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("replacement host should exit cleanly");
    assert_eq!(
        exit_code,
        super::super::server::exit_code::IDLE,
        "replacement host must exit IDLE, never OCCUPIED"
    );
    replacement.join().unwrap();
}
