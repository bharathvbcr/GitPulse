//! Regression tests for the Protocol 7 dual-socket control/output split,
//! bounded control reply writer, per-session delivery queues, and protocol-6
//! legacy inspection.
//!
//! Kept in a `*_tests.rs` file so `tests/supervised_threads.rs` recognizes test
//! helper threads as test-only code.

use super::*;
use crate::terminal::host::compat_v6;
use crate::terminal::host::legacy::{self, LegacyHost, LegacyStatus};
use crate::terminal::host::proto::{
    decode, read_frame, write_frame, Envelope, Hello, HostFrame, Request, PROTOCOL,
};
use crate::terminal::host::server::{self, ServeConfig};
use crate::terminal::{Engine, OutputSink, Place, SpawnRequest, TerminalListing};
use std::io::BufReader;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

struct RunningHost {
    dir: tempfile::TempDir,
    repo: PathBuf,
    socket: PathBuf,
    _done: mpsc::Receiver<i32>,
}

impl RunningHost {
    fn start() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ds7")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let mut git = std::process::Command::new("git");
        crate::test_support::pin_git(&mut git);
        let out = git
            .args(["init", "-b", "main"])
            .current_dir(&repo)
            .output()
            .expect("git init");
        assert!(
            out.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        crate::test_support::trust_repo(&repo);
        let config = ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_secs(30),
            wakeups: None,
        };
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(PROTOCOL));
        let (done_tx, done_rx) = mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-dual-socket-ptyd",
            "unit test dual-socket host",
            move || {
                let _ = done_tx.send(server::serve_for_unit_test(config, Engine::default()));
            },
        )
        .unwrap();
        let bound_by = Instant::now() + Duration::from_secs(10);
        while !socket.exists() && Instant::now() < bound_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            socket.exists(),
            "dual-socket test host never bound its socket"
        );
        Self {
            dir,
            repo,
            socket,
            _done: done_rx,
        }
    }

    fn config(&self) -> HostConfig {
        HostConfig {
            dir: self.dir.path().to_path_buf(),
            binary: Some("/nonexistent/waylode-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        }
    }
}

fn spawn_cmd(repo: &Path, session: &str, program: &str, args: &[&str]) -> SpawnRequest {
    SpawnRequest {
        session_id: session.to_owned(),
        place: Place::Repo {
            repo_path: repo.to_string_lossy().into_owned(),
            start_dir: None,
        },
        rows: 24,
        cols: 80,
        program: Some(program.to_owned()),
        args: Some(args.iter().map(|s| (*s).to_owned()).collect()),
        env: None,
        run_id: None,
        parent_session_id: None,
        child_launcher: None,
        child_title: None,
        token_hash_hex: None,
        isolation: None,
    }
}

fn raw_rpc(
    writer: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    id: u64,
    request: Request,
    payload: &[u8],
) -> Result<serde_json::Value, String> {
    write_frame(writer, &Envelope { id, request }, payload).map_err(|e| e.to_string())?;
    let Some((header, _)) = read_frame(reader).map_err(|e| e.to_string())? else {
        return Err("unexpected EOF".into());
    };
    let frame: HostFrame = decode(&header).map_err(|e| e.to_string())?;
    match frame {
        HostFrame::Reply {
            id: reply_id,
            ok,
            error,
        } => {
            assert_eq!(reply_id, id, "reply id mismatch");
            if let Some(err) = error {
                Err(err)
            } else {
                Ok(ok.unwrap_or(serde_json::Value::Null))
            }
        }
        other => Err(format!("expected Reply on control stream, got {other:?}")),
    }
}

fn connect_paired_raw(
    socket: &Path,
) -> Result<(UnixStream, BufReader<UnixStream>, UnixStream), String> {
    let mut control = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    control
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    control
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut control_reader = BufReader::new(control.try_clone().map_err(|e| e.to_string())?);
    let hello_val = raw_rpc(
        &mut control,
        &mut control_reader,
        1,
        Request::Hello {
            protocol: PROTOCOL,
            build: crate::updates::CURRENT_VERSION.to_owned(),
        },
        &[],
    )?;
    let hello: Hello = serde_json::from_value(hello_val).map_err(|e| e.to_string())?;
    let token = hello
        .output_token
        .ok_or_else(|| "missing output_token in Hello".to_owned())?;

    let mut output = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    output
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    output
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut output_reader = BufReader::new(output.try_clone().map_err(|e| e.to_string())?);
    raw_rpc(
        &mut output,
        &mut output_reader,
        2,
        Request::BindOutput { token },
        &[],
    )?;
    Ok((control, control_reader, output))
}

/// Acceptance criterion 1:
/// Flood 3 hosted PTY sessions with continuous 64 KiB output chunks while a 4th
/// sends keystrokes (`write_blocking`) without head-of-line stalls.
#[test]
fn flooding_three_sessions_does_not_stall_fourth_session_writes() {
    let host = RunningHost::start();
    let client = HostClient::new(host.config());
    let events: Arc<dyn SessionEvents> = Arc::new(NoopEvents);
    client.set_events(events.clone());
    client.connect().unwrap();

    let flood_bytes = [
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    ];

    for (idx, counter) in flood_bytes.iter().enumerate() {
        let id = format!("term-100-{idx:x}");
        let c = client.clone();
        let id_for_sink = id.clone();
        let counter = counter.clone();
        let sink = OutputSink::from_fn(move |_, chunk| {
            if let Some(bytes) = chunk {
                counter.fetch_add(bytes.len(), Ordering::AcqRel);
                let _ = c.ack(&id_for_sink, bytes.len());
            }
            Ok(())
        });
        client
            .spawn(
                events.clone(),
                spawn_cmd(
                    &host.repo,
                    &id,
                    "/bin/sh",
                    &["-c", "dd if=/dev/zero bs=65536 2>/dev/null | tr '\\0' 'A'"],
                ),
                sink,
                None,
            )
            .unwrap();
    }

    let (echo_tx, echo_rx) = mpsc::channel::<Vec<u8>>();
    let c_echo = client.clone();
    let echo_sink = OutputSink::from_fn(move |_, chunk| {
        if let Some(bytes) = chunk {
            let _ = echo_tx.send(bytes.to_vec());
            let _ = c_echo.ack("term-104-a", bytes.len());
        }
        Ok(())
    });
    client
        .spawn(
            events.clone(),
            spawn_cmd(&host.repo, "term-104-a", "/bin/cat", &[]),
            echo_sink,
            None,
        )
        .unwrap();

    // Wait until all 3 flooding sessions are actively streaming output.
    let flood_deadline = Instant::now() + Duration::from_secs(10);
    while flood_bytes
        .iter()
        .any(|c| c.load(Ordering::Acquire) < 64 * 1024)
    {
        assert!(
            Instant::now() < flood_deadline,
            "flooding sessions did not stream 64 KiB each in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Send 15 keystroke bursts to the 4th session while the 3 flooders run.
    let mut accumulated = String::new();
    for i in 0..15 {
        let marker = format!("KEYSTROKE_{i}");
        let line = format!("{marker}\n");
        let start = Instant::now();
        client
            .write_blocking("term-104-a", line.as_bytes())
            .unwrap();
        let write_elapsed = start.elapsed();
        assert!(
            write_elapsed < Duration::from_secs(1),
            "write_blocking #{i} stalled for {write_elapsed:?} under 3-session output flood"
        );

        let echo_deadline = Instant::now() + Duration::from_secs(3);
        while !accumulated.contains(&marker) {
            let left = echo_deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "interactive session did not echo {marker} in time under output flood"
            );
            if let Ok(chunk) = echo_rx.recv_timeout(left) {
                accumulated.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
    }

    let _ = client.stop_all();
}

/// Acceptance criterion 2:
/// Verify `serve_connection` keeps reading and answering `Request::Write` while
/// the output stream writer is blocked under backpressure.
#[test]
fn serve_connection_answers_write_while_output_writer_is_blocked() {
    let host = RunningHost::start();
    let (mut control, mut control_reader, _unread_output) =
        connect_paired_raw(&host.socket).unwrap();

    // Spawn a high-volume session that fills the unread output socket buffer,
    // and a quiet session that we will send Request::Write frames to.
    raw_rpc(
        &mut control,
        &mut control_reader,
        10,
        Request::Spawn {
            request: spawn_cmd(
                &host.repo,
                "term-201-a",
                "/bin/sh",
                &[
                    "-c",
                    "dd if=/dev/zero bs=65536 count=64 2>/dev/null | tr '\\0' 'B'",
                ],
            ),
        },
        &[],
    )
    .unwrap();

    raw_rpc(
        &mut control,
        &mut control_reader,
        11,
        Request::Spawn {
            request: spawn_cmd(&host.repo, "term-202-b", "/bin/cat", &[]),
        },
        &[],
    )
    .unwrap();

    // Give the noisy session time to saturate the kernel send buffer on
    // `_unread_output`, blocking the host's output writer under backpressure.
    std::thread::sleep(Duration::from_millis(250));

    for i in 0..10u64 {
        let start = Instant::now();
        raw_rpc(
            &mut control,
            &mut control_reader,
            100 + i,
            Request::Write {
                session: "term-202-b".to_owned(),
            },
            b"ping\n",
        )
        .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "control Request::Write #{i} stalled for {elapsed:?} while output writer was blocked"
        );
    }

    let _ = raw_rpc(
        &mut control,
        &mut control_reader,
        200,
        Request::StopAll,
        &[],
    );
}

/// Acceptance criterion 3:
/// Verify a slow `OutputSink` on one session does not delay `OutputSink`
/// delivery or `input_lane` acquisition on another session.
#[test]
fn slow_output_sink_on_one_session_does_not_delay_other_session_or_input_lane() {
    let host = RunningHost::start();
    let client = HostClient::new(host.config());
    let events: Arc<dyn SessionEvents> = Arc::new(NoopEvents);
    client.set_events(events.clone());
    client.connect().unwrap();

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let release_slow = Arc::new(AtomicBool::new(false));
    let release_for_sink = release_slow.clone();
    let entered_once = Arc::new(AtomicBool::new(false));
    let slow_sink = OutputSink::from_fn(move |_, _| {
        if !entered_once.swap(true, Ordering::AcqRel) {
            let _ = entered_tx.send(());
            let deadline = Instant::now() + Duration::from_secs(5);
            while !release_for_sink.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    });

    client
        .spawn(
            events.clone(),
            spawn_cmd(
                &host.repo,
                "term-301-a",
                "/bin/sh",
                &["-c", "echo BLOCK_ME; sleep 30"],
            ),
            slow_sink,
            None,
        )
        .unwrap();

    let (fast_tx, fast_rx) = mpsc::channel::<Vec<u8>>();
    let c_fast = client.clone();
    let fast_sink = OutputSink::from_fn(move |_, chunk| {
        if let Some(bytes) = chunk {
            let _ = fast_tx.send(bytes.to_vec());
            let _ = c_fast.ack("term-302-b", bytes.len());
        }
        Ok(())
    });
    client
        .spawn(
            events.clone(),
            spawn_cmd(&host.repo, "term-302-b", "/bin/cat", &[]),
            fast_sink,
            None,
        )
        .unwrap();

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("slow session OutputSink never entered");

    // While `term-301-a`'s OutputSink is actively blocked, `term-302-b` must acquire
    // its input_lane, send input, and receive output without waiting on `term-301-a`.
    let start = Instant::now();
    let lane = client
        .input_lane("term-302-b")
        .expect("term-302-b input_lane missing");
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "input_lane acquisition was delayed by slow-a"
    );
    let c_write = client.clone();
    tauri::async_runtime::block_on(lane.run("write", move || {
        c_write.write_blocking("term-302-b", b"UNBLOCKED_B\n")
    }))
    .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "fast-b write_blocking on input_lane was delayed by slow-a"
    );

    let mut received = String::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !received.contains("UNBLOCKED_B") {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "fast-b OutputSink was delayed while slow-a was blocked (got: {received:?})"
        );
        if let Ok(chunk) = fast_rx.recv_timeout(left) {
            received.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    release_slow.store(true, Ordering::Release);
    let _ = client.stop_all();
}

/// Acceptance criterion 4:
/// Confirm dropping either the control stream or the output stream detaches all
/// sessions cleanly and allows a fresh app reconnect.
#[test]
fn dropping_control_or_output_stream_detaches_cleanly_and_allows_reconnect() {
    let host = RunningHost::start();

    // 1. Connect paired streams and spawn a long-lived session.
    let (mut control, mut control_reader, output) = connect_paired_raw(&host.socket).unwrap();
    raw_rpc(
        &mut control,
        &mut control_reader,
        10,
        Request::Spawn {
            request: spawn_cmd(&host.repo, "term-401-a", "/bin/sleep", &["60"]),
        },
        &[],
    )
    .unwrap();

    let listed: Vec<TerminalListing> = serde_json::from_value(
        raw_rpc(&mut control, &mut control_reader, 11, Request::List, &[]).unwrap(),
    )
    .unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].detached, "session should be attached initially");

    // 2. Drop ONLY the output stream; the host must close the paired control
    //    stream, detach all sessions, and accept a fresh reconnect.
    drop(output);
    let eof_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match read_frame(&mut control_reader) {
            Ok(None) | Err(_) => break,
            Ok(Some(_)) => {
                assert!(
                    Instant::now() < eof_deadline,
                    "control stream was not closed after output stream dropped"
                );
            }
        }
    }
    drop(control);
    drop(control_reader);

    // 3. Fresh reconnect must succeed and see the session alive and detached.
    let (mut control2, mut control_reader2, output2) = connect_paired_raw(&host.socket).unwrap();
    let listed2: Vec<TerminalListing> = serde_json::from_value(
        raw_rpc(&mut control2, &mut control_reader2, 20, Request::List, &[]).unwrap(),
    )
    .unwrap();
    assert_eq!(listed2.len(), 1);
    assert_eq!(listed2[0].id, "term-401-a");
    assert!(
        listed2[0].detached,
        "dropping output stream must detach sessions without killing them"
    );

    // Re-attach the session so we can verify dropping the control stream also detaches it.
    raw_rpc(
        &mut control2,
        &mut control_reader2,
        21,
        Request::Attach {
            session: "term-401-a".to_owned(),
            cols: 80,
            rows: 24,
        },
        &[],
    )
    .unwrap();

    // 4. Drop ONLY the control stream; the host must close the paired output
    //    stream and detach all sessions cleanly.
    drop(control2);
    drop(control_reader2);
    let mut output_reader2 = BufReader::new(output2);
    let eof_deadline2 = Instant::now() + Duration::from_secs(3);
    loop {
        match read_frame(&mut output_reader2) {
            Ok(None) | Err(_) => break,
            Ok(Some(_)) => {
                assert!(
                    Instant::now() < eof_deadline2,
                    "output stream was not closed after control stream dropped"
                );
            }
        }
    }
    drop(output_reader2);

    // 5. Third reconnect succeeds and still sees the surviving detached session.
    let (mut control3, mut control_reader3, _output3) = connect_paired_raw(&host.socket).unwrap();
    let listed3: Vec<TerminalListing> = serde_json::from_value(
        raw_rpc(&mut control3, &mut control_reader3, 30, Request::List, &[]).unwrap(),
    )
    .unwrap();
    assert_eq!(listed3.len(), 1);
    assert_eq!(listed3[0].id, "term-401-a");
    assert!(
        listed3[0].detached,
        "dropping control stream must detach sessions without killing them"
    );

    let _ = raw_rpc(
        &mut control3,
        &mut control_reader3,
        31,
        Request::StopAll,
        &[],
    );
}

/// Acceptance criterion 5:
/// Confirm a protocol-7 client detects a running protocol-6 host via `legacy`
/// inspection without crashing or hanging.
#[test]
fn protocol_seven_client_detects_and_inspects_running_protocol_six_host() {
    let dir = tempfile::Builder::new()
        .prefix("v6l")
        .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
        .unwrap();
    let sock = dir
        .path()
        .join(crate::terminal::host::socket_name(compat_v6::PROTOCOL));
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop_srv = stop.clone();
    let killed_srv = killed.clone();

    let server = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            while let Ok(Some((header, _))) = read_frame(&mut reader) {
                let Ok(compat_v6::Envelope { id, request }) =
                    decode::<compat_v6::Envelope>(&header)
                else {
                    break;
                };
                let reply = match request {
                    compat_v6::Request::Hello { protocol, .. } => {
                        if protocol != compat_v6::PROTOCOL {
                            compat_v6::HostFrame::Reply {
                                id,
                                ok: None,
                                error: Some(format!("expected 6, got {protocol}")),
                            }
                        } else {
                            compat_v6::HostFrame::Reply {
                                id,
                                ok: Some(
                                    serde_json::to_value(compat_v6::Hello {
                                        protocol: compat_v6::PROTOCOL,
                                        build: "0.2.0-v6".to_owned(),
                                        pid: std::process::id(),
                                        sessions: 1,
                                    })
                                    .unwrap(),
                                ),
                                error: None,
                            }
                        }
                    }
                    compat_v6::Request::List => compat_v6::HostFrame::Reply {
                        id,
                        ok: Some(
                            serde_json::to_value(vec![compat_v6::Listing {
                                id: "legacy-v6-sess".to_owned(),
                                shell: "/bin/zsh".to_owned(),
                                cwd: "/tmp".to_owned(),
                                repo: "/tmp".to_owned(),
                                launcher: None,
                                run_id: None,
                                detached: true,
                                ending: false,
                                parent_session_id: None,
                                title: Some("old-v6-tab".to_owned()),
                                name: None,
                                quiet_ms: Some(120),
                            }])
                            .unwrap(),
                        ),
                        error: None,
                    },
                    compat_v6::Request::Transcript { .. } => compat_v6::HostFrame::Reply {
                        id,
                        ok: Some(
                            serde_json::to_value(crate::terminal::TranscriptRead::Found(
                                crate::terminal::TranscriptTail {
                                    data_b64: "aGk=".into(),
                                    bytes: 2,
                                    retained: 2,
                                    total_bytes: 2,
                                    truncated: false,
                                    rotated: false,
                                    clipped: false,
                                    gap_markers: 0,
                                    unrecorded_bytes: 0,
                                    redacted: false,
                                    live: true,
                                    settled: true,
                                    recording_error: None,
                                    run_id: None,
                                },
                            ))
                            .unwrap(),
                        ),
                        error: None,
                    },
                    compat_v6::Request::Kill { session } => {
                        killed_srv.lock().unwrap().push(session);
                        compat_v6::HostFrame::Reply {
                            id,
                            ok: Some(serde_json::Value::Null),
                            error: None,
                        }
                    }
                };
                if write_frame(&mut stream, &reply, &[]).is_err() {
                    break;
                }
            }
        }
    });

    assert_eq!(PROTOCOL, 7);
    assert!(legacy::has_compat(compat_v6::PROTOCOL));

    let scan = legacy::discover(dir.path(), PROTOCOL);
    assert_eq!(scan.hosts.len(), 1);
    assert_eq!(scan.hosts[0].protocol, compat_v6::PROTOCOL);
    match &scan.hosts[0].status {
        LegacyStatus::Listed { info, sessions } => {
            assert_eq!(info.protocol, compat_v6::PROTOCOL);
            assert_eq!(info.build, "0.2.0-v6");
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].id, "legacy-v6-sess");
        }
        other => panic!("expected Listed for protocol-6 host, got {other:?}"),
    }

    let mut legacy_host = LegacyHost::connect(dir.path(), compat_v6::PROTOCOL).unwrap();
    let tail = legacy_host
        .transcript_tail("legacy-v6-sess", 4096, false)
        .unwrap();
    assert!(matches!(
        tail,
        crate::terminal::TranscriptRead::Found(ref t) if t.data_b64 == "aGk="
    ));
    legacy_host.kill("legacy-v6-sess").unwrap();
    assert_eq!(*killed.lock().unwrap(), vec!["legacy-v6-sess".to_owned()]);
    drop(legacy_host);

    stop.store(true, Ordering::Release);
    server.join().unwrap();
}

struct NoopEvents;

impl SessionEvents for NoopEvents {
    fn loss(&self, _: crate::terminal::TerminalLossPayload) {}
    fn notice(&self, _: crate::alerts::Notice) {}
    fn scan_drops(&self, _: u64) {}
    fn exit(&self, _: crate::terminal::SessionEnded) {}
}
