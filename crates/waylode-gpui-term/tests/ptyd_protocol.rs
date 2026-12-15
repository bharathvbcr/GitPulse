//! Integration tests for the direct `waylode-ptyd` Unix-socket binary frame
//! client (`Hello`, `Attach`, `Write`, `Resize`, `Ack`, `Output`), AccessKit
//! platform gap catalog, and benchmark spread calculations.

#[cfg(unix)]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::time::Duration;

use waylode_gpui_term::a11y::{observed_platform_gaps, TerminalA11yMetadata};
use waylode_gpui_term::metrics::{BenchmarkReport, RunSnapshot, SpreadStats};
#[cfg(unix)]
use waylode_gpui_term::ptyd_client::{
    read_frame, write_frame, Envelope, HelloReply, HostFrame, PtyEvent, PtydClient, Request,
    PROTOCOL,
};

#[cfg(unix)]
#[test]
fn ptyd_client_speaks_protocol_6_binary_frames_without_base64() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("ptyd-v6.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind unix socket");

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut received_writes: Vec<Vec<u8>> = Vec::new();
        let mut received_acks: Vec<usize> = Vec::new();
        let mut received_resizes: Vec<(u16, u16)> = Vec::new();

        while let Ok(Some((header, payload))) = read_frame(&mut stream) {
            let env: Envelope = serde_json::from_slice(&header).expect("decode envelope");
            match env.request {
                Request::Hello { protocol, .. } => {
                    assert_eq!(protocol, PROTOCOL);
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(HelloReply {
                                protocol: PROTOCOL,
                                build: "test-ptyd".into(),
                                pid: std::process::id(),
                                sessions: 1,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                }
                Request::Attach {
                    session,
                    rows,
                    cols,
                } => {
                    assert_eq!(session, "term-1");
                    assert_eq!((rows, cols), (30, 100));
                    // Emit raw binary output frame before Reply (exact ptyd replay order).
                    let output = HostFrame::Output {
                        session: session.clone(),
                    };
                    write_frame(&mut stream, &output, "\x1b[32mhello 🚀\r\n".as_bytes()).unwrap();
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!({ "id": session })),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                }
                Request::Write { session } => {
                    assert_eq!(session, "term-1");
                    received_writes.push(payload);
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                }
                Request::Resize {
                    session,
                    rows,
                    cols,
                } => {
                    assert_eq!(session, "term-1");
                    received_resizes.push((rows, cols));
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                }
                Request::Ack { session, bytes } => {
                    assert_eq!(session, "term-1");
                    received_acks.push(bytes);
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                }
                Request::Detach { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    write_frame(&mut stream, &reply, &[]).unwrap();
                    break;
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
        (received_writes, received_resizes, received_acks)
    });

    let client = PtydClient::connect(&sock_path).expect("connect");
    let hello = client.hello("waylode-gpui-term-test").expect("hello");
    assert_eq!(hello.protocol, PROTOCOL);
    assert_eq!(hello.sessions, 1);

    client.attach("term-1", 30, 100).expect("attach");

    // Verify raw binary bytes arrive unmodified (no base64).
    let ev = client
        .recv_event_timeout(Duration::from_secs(2))
        .expect("output event");
    match ev {
        PtyEvent::Output { session, bytes, .. } => {
            assert_eq!(session, "term-1");
            assert_eq!(bytes, b"\x1b[32mhello \xf0\x9f\x9a\x80\r\n");
            client.ack("term-1", bytes.len()).expect("ack");
        }
        other => panic!("expected Output event, got {other:?}"),
    }

    // Raw binary keystroke payload including non-UTF8 byte 0xff.
    client.write("term-1", b"\x1b[A\xff").expect("write");
    client.resize("term-1", 40, 120).expect("resize");
    client.detach("term-1").expect("detach");

    let (writes, resizes, acks) = server.join().expect("server thread");
    assert_eq!(writes, vec![b"\x1b[A\xff".to_vec()]);
    assert_eq!(resizes, vec![(40, 120)]);
    assert_eq!(acks, vec![b"\x1b[32mhello \xf0\x9f\x9a\x80\r\n".len()]);
}

#[test]
fn spread_stats_and_markdown_table_report_min_median_max_spread() {
    let stats = SpreadStats::from_samples(&[4.0, 1.0, 3.0, 2.0, 5.0]);
    assert_eq!(stats.samples, 5);
    assert_eq!(stats.min, 1.0);
    assert_eq!(stats.median, 3.0);
    assert_eq!(stats.max, 5.0);
    assert_eq!(stats.spread, 4.0);

    let report = BenchmarkReport::from_runs(vec![
        RunSnapshot {
            run_index: 1,
            bytes_processed: 20_000,
            frame_time_ms: SpreadStats::from_samples(&[0.5, 0.8]),
            input_latency_ms: SpreadStats::from_samples(&[1.2]),
            rss_mib: 22.0,
            idle_cpu_pct: 0.1,
        },
        RunSnapshot {
            run_index: 2,
            bytes_processed: 20_000,
            frame_time_ms: SpreadStats::from_samples(&[0.9, 1.1]),
            input_latency_ms: SpreadStats::from_samples(&[1.6]),
            rss_mib: 24.0,
            idle_cpu_pct: 0.2,
        },
    ]);
    let md = report.to_markdown_table();
    assert!(md.contains("Frame time (ms)"));
    assert!(md.contains("Input latency (ms)"));
    assert!(md.contains("Resident memory (MiB)"));
    assert!(md.contains("Idle CPU (%)"));
}

#[test]
fn a11y_metadata_and_platform_gaps_cover_ime_and_accesskit() {
    let meta = TerminalA11yMetadata::from_state(
        "agent-1",
        36,
        120,
        "$ cargo test".into(),
        true,
        true,
        "1 of 3".into(),
    );
    assert_eq!(meta.role, "TextInput");
    assert!(meta.label.contains("agent-1"));
    assert!(meta.description.contains("Scrolled back"));

    let gaps = observed_platform_gaps();
    assert!(gaps.iter().any(|g| g.area == "IME"));
    assert!(gaps.iter().any(|g| g.area == "AccessKit"));
    assert!(gaps.iter().any(|g| g.area.contains("Pre-1.0")));
}
