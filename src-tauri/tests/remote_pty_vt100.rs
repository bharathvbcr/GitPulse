use base64::Engine;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_lib::remote::config::RemoteApprovalPolicy;
use waylode_lib::remote::pty_gate::{sha256_hex, LossyPtyDiffBuffer, PtyInputGate};
use waylode_lib::remote::ptyd_handoff::{
    PtydHandoffCoordinator, RemotePtyEmulator, TakeoverPtydRequest, MAX_PTY_PLAINTEXT_BYTES,
};
use waylode_lib::remote::revocations::{
    issue_device_certificate, issue_revocation_list, DeviceCertificate, DeviceKind, RevocationCache,
};
use waylode_lib::remote::tunnel::RemotePtyTunnelHandler;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, sign_approval_decision_software, x25519_public_from_secret,
};
use waylode_protocol::wire::{ApprovalDecisionKind, ControlPlaneEvent};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn random_test_nonce() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS CSPRNG should provide test nonce entropy");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn kat_p256_keypair() -> ([u8; 32], Vec<u8>) {
    let secret = [0x66u8; 32];
    let pub_sec1 = base64::engine::general_purpose::STANDARD
        .decode("Awu7xei8hL0z0dPOA/+smnR/TBmT/dsuyTpBFqhvAip3")
        .unwrap();
    (secret, pub_sec1)
}

fn build_verified_mobile_fixture(
    now: i64,
    revoked_ids: Vec<String>,
) -> ([u8; 32], DeviceCertificate, RevocationCache) {
    let identity_seed = [0xA1u8; 32];
    let identity_pub = ed25519_public_from_secret(&identity_seed);
    let mobile_ed_pub = ed25519_public_from_secret(&[0xB2u8; 32]);
    let mobile_x_secret = [0xC3u8; 32];
    let mobile_x_pub = x25519_public_from_secret(&mobile_x_secret);
    let (mobile_p256_secret, p256_sec1) = kat_p256_keypair();

    let cert = issue_device_certificate(
        &identity_seed,
        "mob-iphone-1",
        DeviceKind::Mobile,
        "iPhone 16 Pro",
        &mobile_ed_pub,
        &mobile_x_pub,
        Some(&p256_sec1),
        now - 60,
        now + 7 * 24 * 3600,
    )
    .unwrap();

    let rev_list =
        issue_revocation_list(&identity_seed, 5, now - 30, now + 3600, revoked_ids).unwrap();
    let mut cache = RevocationCache::new(identity_pub, Duration::from_secs(900));
    cache.update(rev_list, now).unwrap();

    (mobile_p256_secret, cert, cache)
}

#[test]
fn remote_vt100_emulator_renders_ansi_utf8_diffs_history_and_bounds_frame_size() {
    let mut emu = RemotePtyEmulator::new("claude:repo:1", 6, 40);
    // Feed scrollback + ANSI colored UTF-8 text.
    for i in 0..12 {
        emu.process(format!("history line {i:02}\r\n").as_bytes());
    }
    emu.process(b"\x1b[1;32mok\x1b[0m \xe2\x9c\x93 \x1b[38;2;255;85;85mFAIL\x1b[0m");

    let snap = emu.render_snapshot(None, None);
    let snap_bytes = serde_json::to_vec(&snap).unwrap();
    assert!(
        snap_bytes.len() <= MAX_PTY_PLAINTEXT_BYTES,
        "snapshot must stay within MAX_PTY_FRAME_BYTES budget"
    );

    let ControlPlaneEvent::PtyScreenSnapshot {
        snapshot_seq,
        rows,
        cols,
        lines,
        total_history_lines,
        has_more_history,
        history_only,
        ..
    } = snap
    else {
        panic!("expected PtyScreenSnapshot");
    };
    assert_eq!(snapshot_seq, 1);
    assert_eq!((rows, cols), (6, 40));
    assert!(!history_only);
    assert!(total_history_lines > 0);
    assert!(has_more_history);

    // Verify no raw ANSI escape sequences leaked and UTF-8 + styles are preserved.
    let rendered_all: String = lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.text.as_str()))
        .collect();
    assert!(!rendered_all.contains('\x1b'));
    assert!(rendered_all.contains("ok"));
    assert!(rendered_all.contains("✓"));
    assert!(rendered_all.contains("FAIL"));
    let has_green_bold = lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.text == "ok" && s.bold && s.fg.as_deref() == Some("ansi:2"))
    });
    assert!(has_green_bold, "expected bold ANSI green span for 'ok'");
    let has_rgb_red = lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.text == "FAIL" && s.fg.as_deref() == Some("#ff5555"))
    });
    assert!(has_rgb_red, "expected RGB #ff5555 span for 'FAIL'");

    // Request earlier history page.
    let hist_page = emu.render_snapshot(Some(2), Some(5));
    let ControlPlaneEvent::PtyScreenSnapshot {
        history_lines,
        history_only,
        lines: page_vis,
        ..
    } = hist_page
    else {
        panic!("expected history PtyScreenSnapshot");
    };
    assert!(history_only);
    assert!(page_vis.is_empty());
    assert!(!history_lines.is_empty());
    assert!(history_lines.len() <= 5);

    // Incremental diff only emits changed rows.
    let diff = emu
        .process_and_diff(b"\r\nnext line", 0)
        .expect("expected diff");
    assert!(matches!(
        diff,
        ControlPlaneEvent::PtyScreenDiff {
            base_snapshot_seq: 1,
            diff_seq: 1,
            ..
        }
    ));

    // LossyPtyDiffBuffer drops stale intermediate diffs under backpressure and
    // supersedes queued diffs when a full snapshot arrives.
    let mut diff_buf = LossyPtyDiffBuffer::new(2);
    diff_buf.push(diff.clone());
    diff_buf.push(diff.clone());
    diff_buf.push(diff.clone());
    assert_eq!(diff_buf.len(), 2);
    assert_eq!(diff_buf.dropped_diffs(), 1);
    let fresh_snap = emu.render_snapshot(None, None);
    diff_buf.push(fresh_snap);
    assert_eq!(diff_buf.len(), 1);
    assert_eq!(diff_buf.dropped_diffs(), 3);
}

#[cfg(unix)]
#[test]
fn remote_pty_tunnel_handler_attaches_resizes_enforces_p256_writes_and_tears_down_on_detach_and_takeover(
) {
    use std::io::BufReader;
    use std::os::unix::net::UnixListener;
    use waylode_lib::terminal::host::proto::{self, Envelope, Hello, HostFrame, Request, PROTOCOL};
    use waylode_lib::terminal::{TranscriptRead, TranscriptTail};

    let temp = tempfile::tempdir().unwrap();
    let sock_path = temp.path().join("mock-ptyd-vt100.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let recorded_writes: Arc<Mutex<Vec<(String, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_writes_srv = Arc::clone(&recorded_writes);

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        while let Ok(Some((header, payload))) = proto::read_frame(&mut reader) {
            let env: Envelope = proto::decode(&header).unwrap();
            let reply = match env.request {
                Request::Hello { .. } => HostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "test".into(),
                            pid: 1,
                            sessions: 1,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                Request::Transcript { .. } => {
                    let tail = TranscriptTail {
                        data_b64: base64::engine::general_purpose::STANDARD
                            .encode(b"\x1b[36mprompt$\x1b[0m cargo test\r\n"),
                        bytes: 27,
                        retained: 27,
                        total_bytes: 27,
                        truncated: false,
                        rotated: false,
                        clipped: false,
                        gap_markers: 0,
                        unrecorded_bytes: 0,
                        redacted: true,
                        live: true,
                        settled: true,
                        recording_error: None,
                        run_id: None,
                    };
                    HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::to_value(TranscriptRead::Found(tail)).unwrap()),
                        error: None,
                    }
                }
                Request::Attach { .. } | Request::Resize { .. } | Request::Detach { .. } => {
                    HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    }
                }
                Request::Write { session } => {
                    recorded_writes_srv.lock().unwrap().push((session, payload));
                    HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    }
                }
                Request::DetachAll => break,
                _ => HostFrame::Reply {
                    id: env.id,
                    ok: Some(serde_json::Value::Null),
                    error: None,
                },
            };
            if proto::write_frame(&mut stream, &reply, &[]).is_err() {
                break;
            }
        }
    });

    let now = now_secs();
    let (mob_p256_secret, mob_cert, rev_cache) = build_verified_mobile_fixture(now, vec![]);
    let rev_arc = Arc::new(Mutex::new(rev_cache));

    let coordinator = Arc::new(PtydHandoffCoordinator::new());
    coordinator
        .daemon_attach_ptyd(&sock_path, "test", Duration::from_secs(2))
        .expect("daemon attach ptyd");

    let pty_gate = Arc::new(PtyInputGate::new(
        "host-1",
        true,
        RemoteApprovalPolicy::StepUp,
    ));
    let consent = pty_gate
        .grant_desktop_consent("sess-vt1", "mob-iphone-1", 120, now)
        .expect("grant consent");

    let handler = RemotePtyTunnelHandler::new(
        Arc::clone(&coordinator),
        Arc::clone(&pty_gate),
        Arc::clone(&rev_arc),
    );

    // 1. PtyAttach hydrates from Transcript + Attach and returns a clean VT100 snapshot.
    let snap = handler
        .handle_event(
            "mob-iphone-1",
            &ControlPlaneEvent::PtyAttach {
                session_key: "sess-vt1".into(),
                rows: 24,
                cols: 80,
                history_offset: None,
                history_limit: None,
            },
            Some(&mob_cert),
            now,
        )
        .unwrap()
        .expect("expected snapshot");
    assert_eq!(coordinator.attached_session_count(), 1);
    let ControlPlaneEvent::PtyScreenSnapshot { lines, .. } = snap else {
        panic!("expected PtyScreenSnapshot");
    };
    let text0: String = lines[0].spans.iter().map(|s| s.text.as_str()).collect();
    assert!(text0.contains("prompt$ cargo test"), "got {text0:?}");

    // 2. PtyResize updates viewport size and emits fresh snapshot.
    let resized = handler
        .handle_event(
            "mob-iphone-1",
            &ControlPlaneEvent::PtyResize {
                session_key: "sess-vt1".into(),
                rows: 30,
                cols: 100,
            },
            Some(&mob_cert),
            now,
        )
        .unwrap()
        .expect("expected resized snapshot");
    assert!(matches!(
        resized,
        ControlPlaneEvent::PtyScreenSnapshot {
            rows: 30,
            cols: 100,
            ..
        }
    ));

    // 3. Valid P-256 signed PtyInput passes PtyInputGate and writes to waylode-ptyd.
    let cmd = b"git status\r";
    let cmd_b64 = base64::engine::general_purpose::STANDARD.encode(cmd);
    let cmd_hash = sha256_hex(cmd);
    let first_nonce = random_test_nonce();
    let step_up = sign_approval_decision_software(
        &mob_p256_secret,
        "mob-iphone-1",
        "host-1",
        &consent.token_id,
        &cmd_hash,
        ApprovalDecisionKind::AllowOnce,
        &first_nonce,
        now - 5,
        now + 30,
    )
    .unwrap();
    let valid_input = ControlPlaneEvent::PtyInput {
        session_key: "sess-vt1".into(),
        consent_grant_id: consent.token_id.clone(),
        data_b64: cmd_b64.clone(),
        step_up: step_up.clone(),
    };
    handler
        .handle_event("mob-iphone-1", &valid_input, Some(&mob_cert), now)
        .expect("signed pty input must succeed");
    assert_eq!(recorded_writes.lock().unwrap().len(), 1);
    assert_eq!(recorded_writes.lock().unwrap()[0].1, cmd);

    // 4. Replayed nonce is rejected by PtyInputGate and never written to waylode-ptyd.
    assert!(handler
        .handle_event("mob-iphone-1", &valid_input, Some(&mob_cert), now)
        .is_err());
    assert_eq!(recorded_writes.lock().unwrap().len(), 1);

    // 5. Expired consent is rejected and audited.
    let second_nonce = random_test_nonce();
    let fresh_step_up = sign_approval_decision_software(
        &mob_p256_secret,
        "mob-iphone-1",
        "host-1",
        &consent.token_id,
        &cmd_hash,
        ApprovalDecisionKind::AllowOnce,
        &second_nonce,
        now + 125,
        now + 150,
    )
    .unwrap();
    let expired_input = ControlPlaneEvent::PtyInput {
        session_key: "sess-vt1".into(),
        consent_grant_id: consent.token_id.clone(),
        data_b64: cmd_b64,
        step_up: fresh_step_up,
    };
    assert!(handler
        .handle_event("mob-iphone-1", &expired_input, Some(&mob_cert), now + 130)
        .is_err());
    assert_eq!(recorded_writes.lock().unwrap().len(), 1);

    let audits = pty_gate.audit_entries();
    assert_eq!(audits.len(), 3);
    assert!(audits[0].allowed);
    assert!(!audits[1].allowed);
    assert!(!audits[2].allowed);

    // 6. PtyDetach tears down VT100 emulator immediately.
    handler
        .handle_event(
            "mob-iphone-1",
            &ControlPlaneEvent::PtyDetach {
                session_key: "sess-vt1".into(),
            },
            Some(&mob_cert),
            now,
        )
        .unwrap();
    assert_eq!(coordinator.attached_session_count(), 0);

    // 7. Re-attach then Desktop takeover tears down VT100 state immediately.
    handler
        .handle_event(
            "mob-iphone-1",
            &ControlPlaneEvent::PtyAttach {
                session_key: "sess-vt1".into(),
                rows: 24,
                cols: 80,
                history_offset: None,
                history_limit: None,
            },
            Some(&mob_cert),
            now,
        )
        .unwrap();
    assert_eq!(coordinator.attached_session_count(), 1);

    let ack = coordinator.handle_takeover(TakeoverPtydRequest { desktop_pid: 4242 });
    assert!(ack.released_prior_link);
    assert_eq!(coordinator.attached_session_count(), 0);
    assert!(!coordinator.holds_ptyd_link());

    server.join().unwrap();
}
