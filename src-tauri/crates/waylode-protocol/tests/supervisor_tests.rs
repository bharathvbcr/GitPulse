use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    verify_relay_request, x25519_public_from_secret, NoiseHandshake, RevocationPolicy,
};
use waylode_protocol::supervisor::{
    assert_secure_relay_url, to_http_base_url, to_ws_origin, EpochTracker, HeartbeatWatchdog,
    MobileTransportCallback, MobileTransportConfig, MobileTransportSession, ReconnectBackoff,
    SocketGeneration, SupervisorConfig, TransportConnectionState, RECONNECT_BACKOFF_MAX,
    RECONNECT_BACKOFF_MIN, WS_CLOSE_REVOKED_OR_DOWNGRADED,
};
use waylode_protocol::wire::{DeviceKind, FrameClass, OuterFrame, GPTF_VERSION};
use zeroize::Zeroizing;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Default)]
struct RecordingCallback {
    states: Mutex<Vec<TransportConnectionState>>,
    messages: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
    closes: Mutex<Vec<(u16, String)>>,
}

impl MobileTransportCallback for RecordingCallback {
    fn on_state_change(&self, state: TransportConnectionState) {
        self.states.lock().unwrap().push(state);
    }

    fn on_message(&self, decrypted_json: String) {
        self.messages.lock().unwrap().push(decrypted_json);
    }

    fn on_error(&self, error_message: String) {
        self.errors.lock().unwrap().push(error_message);
    }

    fn on_close(&self, code: u16, reason: String) {
        self.closes.lock().unwrap().push((code, reason));
    }
}

#[test]
fn supervisor_primitives_enforce_backoff_watchdog_generation_and_url_security() {
    // 1. Backoff strictly bounded in [250ms, 15s]
    let mut backoff = ReconnectBackoff::default();
    for i in 0..50u64 {
        let d = backoff.next_delay_with_entropy(i.wrapping_mul(104_729));
        assert!(d >= RECONNECT_BACKOFF_MIN && d <= RECONNECT_BACKOFF_MAX);
    }
    backoff.reset();
    assert_eq!(backoff.next_delay_with_entropy(0), RECONNECT_BACKOFF_MIN);

    // 2. HeartbeatWatchdog tracks activity, pings, and timeout
    let t0 = Instant::now();
    let mut wd = HeartbeatWatchdog::new(Duration::from_secs(10), Duration::from_secs(30), t0);
    assert!(!wd.is_timed_out(t0 + Duration::from_secs(29)));
    assert!(wd.is_timed_out(t0 + Duration::from_secs(30)));
    wd.record_ping_sent(t0 + Duration::from_secs(10));
    assert_eq!(wd.unanswered_pings(), 1);
    wd.record_activity(t0 + Duration::from_secs(12));
    assert_eq!(wd.unanswered_pings(), 0);
    assert!(!wd.is_timed_out(t0 + Duration::from_secs(41)));
    assert!(wd.is_timed_out(t0 + Duration::from_secs(42)));

    // 3. SocketGeneration isolates stale generations
    let gen = SocketGeneration::new();
    let g1 = gen.next();
    assert!(gen.is_current(g1));
    let g2 = gen.next();
    assert!(!gen.is_current(g1));
    assert!(gen.is_current(g2));

    // 4. EpochTracker resets last_seq on epoch advance
    let mut ep = EpochTracker::new("host-1", 0, 0);
    assert_eq!(ep.stream_id(), "host-1:0");
    ep.record_seq(0, 12);
    assert_eq!(ep.last_seq(), 12);
    assert!(ep.advance_epoch(4));
    assert_eq!(ep.host_epoch(), 4);
    assert_eq!(ep.last_seq(), 0);
    assert_eq!(ep.stream_id(), "host-1:4");

    // 5. URL security invariants
    assert!(assert_secure_relay_url("wss://relay.gitpulse.dev/v1/tunnel/ws").is_ok());
    assert!(assert_secure_relay_url("https://relay.gitpulse.dev").is_ok());
    assert!(assert_secure_relay_url("ws://127.0.0.1:9000/v1/tunnel/ws").is_ok());
    assert!(assert_secure_relay_url("http://localhost:9000").is_ok());
    assert!(assert_secure_relay_url("ws://relay.gitpulse.dev/v1/tunnel/ws").is_err());
    assert!(assert_secure_relay_url("https://user:pass@relay.gitpulse.dev").is_err());
    assert_eq!(
        to_http_base_url("wss://relay.gitpulse.dev/v1/tunnel/ws").unwrap(),
        "https://relay.gitpulse.dev"
    );
    assert_eq!(
        to_ws_origin("https://relay.gitpulse.dev").unwrap(),
        "wss://relay.gitpulse.dev"
    );
}

#[tokio::test]
async fn mobile_transport_handles_epoch_bump_rehandshake_foreground_recycle_and_4003() {
    let now = now_secs();
    let identity_seed = [0x11u8; 32];
    let identity_pub = ed25519_public_from_secret(&identity_seed);

    let mob_ed_seed = [0x22u8; 32];
    let mob_ed_pub = ed25519_public_from_secret(&mob_ed_seed);
    let mob_x_secret = [0x33u8; 32];
    let mob_x_pub = x25519_public_from_secret(&mob_x_secret);

    let host_ed_pub = ed25519_public_from_secret(&[0x44u8; 32]);
    let host_x_secret = [0x55u8; 32];
    let host_x_pub = x25519_public_from_secret(&host_x_secret);

    let host_cert = issue_device_certificate(
        &identity_seed,
        "host-mac-1",
        DeviceKind::Desktop,
        "Mac Studio",
        &host_ed_pub,
        &host_x_pub,
        None,
        now - 60,
        now + 3600,
    )
    .unwrap();
    let mob_cert = issue_device_certificate(
        &identity_seed,
        "ios-dev-1",
        DeviceKind::Mobile,
        "iPhone",
        &mob_ed_pub,
        &mob_x_pub,
        None,
        now - 60,
        now + 3600,
    )
    .unwrap();
    let rev_list = issue_revocation_list(&identity_seed, 1, now - 60, now + 3600, vec![]).unwrap();
    let rev_json = serde_json::to_string(&rev_list).unwrap();

    // Local combined HTTP + WebSocket mock relay on 127.0.0.1
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ws_connections = Arc::new(Mutex::new(0usize));
    let ws_connections_srv = Arc::clone(&ws_connections);
    let rev_list_srv = rev_list.clone();
    let mob_cert_srv = mob_cert.clone();

    let server_task = tokio::spawn(async move {
        let mut ws_conn_idx = 0usize;
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut peek_buf = [0u8; 2048];
            let n = match stream.peek(&mut peek_buf).await {
                Ok(n) if n > 0 => n,
                _ => continue,
            };
            let head = String::from_utf8_lossy(&peek_buf[..n]);
            if head.starts_with("GET /v1/identity/revocations ") {
                let mut req_buf = vec![0u8; n];
                let _ = stream.read_exact(&mut req_buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    rev_json.len(),
                    rev_json
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
                continue;
            }

            // WebSocket tunnel connection
            ws_conn_idx += 1;
            *ws_connections_srv.lock().unwrap() = ws_conn_idx;
            let conn_num = ws_conn_idx;
            let rev_list_c = rev_list_srv.clone();
            let mob_cert_c = mob_cert_srv.clone();

            tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_hdr_async(
                    stream,
                    move |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                          resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                        let uri = req.uri().to_string();
                        let ts: i64 = req
                            .headers()
                            .get("X-GitPulse-Timestamp")
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .parse()
                            .unwrap();
                        let sig = req
                            .headers()
                            .get("X-GitPulse-Signature")
                            .unwrap()
                            .to_str()
                            .unwrap();
                        verify_relay_request(&mob_ed_pub, "GET", &uri, ts, &[], sig)
                            .expect("WS upgrade Ed25519 signature must verify");
                        Ok(resp)
                    },
                )
                .await
                .unwrap();

                let (mut sink, mut src) = ws.split();

                // Helper to accept a Noise IK init and reply with noise_ik_resp
                let accept_handshake = |init_text: &str, expected_epoch: u64| {
                    let v: serde_json::Value = serde_json::from_str(init_text).unwrap();
                    assert_eq!(v["type"], "noise_ik_init");
                    let expected_stream = format!("host-mac-1:{expected_epoch}");
                    assert_eq!(v["stream_id"], expected_stream);
                    let msg1 = STANDARD
                        .decode(v["handshake_init_b64"].as_str().unwrap())
                        .unwrap();
                    let mut resp_hs = NoiseHandshake::new_responder(
                        &host_x_secret,
                        &mob_cert_c,
                        &identity_pub,
                        RevocationPolicy::Enforced {
                            list: &rev_list_c,
                            min_version: 1,
                        },
                        now,
                        &expected_stream,
                        expected_epoch,
                    )
                    .unwrap();
                    let _ = resp_hs.read_message(&msg1).unwrap();
                    let msg2 = resp_hs.write_message(&[]).unwrap();
                    let session = resp_hs.into_transport().unwrap();
                    let resp_msg = serde_json::json!({
                        "type": "noise_ik_resp",
                        "stream_id": expected_stream,
                        "handshake_resp_b64": STANDARD.encode(&msg2),
                    });
                    (session, resp_msg.to_string())
                };

                if conn_num == 1 {
                    // Cold-start epoch 0 handshake
                    let first = src.next().await.unwrap().unwrap().into_text().unwrap();
                    let (_sess0, resp0) = accept_handshake(&first, 0);
                    sink.send(Message::Text(resp0.into())).await.unwrap();

                    // Send forbidden plaintext event — mobile MUST reject it
                    sink.send(Message::Text(
                        serde_json::json!({
                            "type": "approval_created",
                            "host_epoch": 0,
                            "seq": 1
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();

                    // Now simulate host restart -> cursor_gap advancing epoch from 0 -> 5!
                    sink.send(Message::Text(
                        serde_json::json!({
                            "type": "cursor_gap",
                            "current_epoch": 5,
                            "oldest_available_seq": 1,
                            "latest_seq": 2
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();

                    // Mobile must automatically initiate Noise IK re-handshake for host-mac-1:5!
                    let reinit = loop {
                        match src.next().await.unwrap().unwrap() {
                            Message::Text(t) => break t,
                            Message::Ping(p) => {
                                sink.send(Message::Pong(p)).await.unwrap();
                            }
                            _ => {}
                        }
                    };
                    let (mut sess5, resp5) = accept_handshake(&reinit, 5);
                    sink.send(Message::Text(resp5.into())).await.unwrap();

                    // Send encrypted inbox_snapshot on epoch 5!
                    let snap = serde_json::json!({
                        "type": "inbox_snapshot",
                        "host_epoch": 5,
                        "seq": 2,
                        "sessions": [],
                        "open_tickets": [],
                        "probe_gaps": []
                    })
                    .to_string();
                    let ct = sess5.encrypt(snap.as_bytes()).unwrap();
                    let outer = OuterFrame {
                        v: GPTF_VERSION,
                        frame_id: "host-mac-1:5:1".into(),
                        stream_id: "host-mac-1:5".into(),
                        seq: sess5.send_seq(),
                        from_device: "host-mac-1".into(),
                        to_devices: vec!["ios-dev-1".into()],
                        ttl_sec: 120,
                        class: FrameClass::Control,
                        ciphertext_b64: STANDARD.encode(&ct),
                    };
                    sink.send(Message::Text(serde_json::to_string(&outer).unwrap().into()))
                        .await
                        .unwrap();

                    // Keep socket open until mobile recycles via notify_foreground()
                    while let Some(Ok(msg)) = src.next().await {
                        if matches!(msg, Message::Close(_)) {
                            break;
                        }
                    }
                } else {
                    // Second connection after notify_foreground(): already at epoch 5!
                    let init = loop {
                        match src.next().await.unwrap().unwrap() {
                            Message::Text(t) => break t,
                            Message::Ping(p) => {
                                sink.send(Message::Pong(p)).await.unwrap();
                            }
                            _ => {}
                        }
                    };
                    let (_sess5, resp5) = accept_handshake(&init, 5);
                    sink.send(Message::Text(resp5.into())).await.unwrap();

                    // Close with 4003 to test permanent revocation
                    sink.send(Message::Close(Some(CloseFrame {
                        code: CloseCode::from(WS_CLOSE_REVOKED_OR_DOWNGRADED),
                        reason: "device_revoked".into(),
                    })))
                    .await
                    .unwrap();
                }
            });
        }
    });

    let cb = Arc::new(RecordingCallback::default());
    let session = MobileTransportSession::start(
        MobileTransportConfig {
            relay_base_url: format!("ws://{addr}/v1/tunnel/ws"),
            device_id: "ios-dev-1".into(),
            ed25519_seed: Zeroizing::new(mob_ed_seed),
            local_x25519_secret: Zeroizing::new(mob_x_secret),
            identity_pub_ed25519: identity_pub,
            host_id: "host-mac-1".into(),
            remote_cert_json: serde_json::to_string(&host_cert).unwrap(),
            device_cert_json: Some(serde_json::to_string(&mob_cert).unwrap()),
            initial_host_epoch: 0,
            initial_last_seq: 0,
            supervisor: SupervisorConfig {
                heartbeat_interval: Duration::from_secs(5),
                read_timeout: Duration::from_secs(15),
                handshake_timeout: Duration::from_secs(5),
                backoff_min: Duration::from_millis(20),
                backoff_max: Duration::from_millis(50),
            },
        },
        Arc::clone(&cb) as Arc<dyn MobileTransportCallback>,
    )
    .unwrap();

    // Wait until epoch-5 inbox_snapshot is decrypted and delivered!
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if cb
            .messages
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("inbox_snapshot") && m.contains("\"host_epoch\":5"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for epoch 5 inbox_snapshot"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Plaintext approval_created must NEVER have been delivered to on_message
    assert!(
        !cb.messages
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("approval_created")),
        "plaintext frame must be rejected fail-closed"
    );
    assert!(
        cb.errors
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("Rejected unencrypted")),
        "expected error for rejected plaintext frame"
    );

    let gen_before = session.generation();
    // Trigger foreground resume recycle -> must establish connection #2 and then receive 4003
    session.notify_foreground().unwrap();

    let deadline2 = Instant::now() + Duration::from_secs(5);
    loop {
        if session.connection_state() == TransportConnectionState::Revoked {
            break;
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for 4003 Revoked state"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(session.generation() > gen_before);
    assert_eq!(*ws_connections.lock().unwrap(), 2);
    assert!(cb
        .closes
        .lock()
        .unwrap()
        .iter()
        .any(|(code, _)| *code == WS_CLOSE_REVOKED_OR_DOWNGRADED));
    assert!(session.send_encrypted_event(r#"{"type":"ping"}"#).is_err());

    session.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
}

#[tokio::test]
async fn mobile_transport_watchdog_recovers_from_silent_half_open_peer() {
    let now = now_secs();
    let identity_seed = [0x61u8; 32];
    let identity_pub = ed25519_public_from_secret(&identity_seed);
    let mob_ed_seed = [0x62u8; 32];
    let mob_ed_pub = ed25519_public_from_secret(&mob_ed_seed);
    let mob_x_secret = [0x63u8; 32];
    let mob_x_pub = x25519_public_from_secret(&mob_x_secret);
    let host_ed_pub = ed25519_public_from_secret(&[0x64u8; 32]);
    let host_x_secret = [0x65u8; 32];
    let host_x_pub = x25519_public_from_secret(&host_x_secret);

    let host_cert = issue_device_certificate(
        &identity_seed,
        "host-mac-2",
        DeviceKind::Desktop,
        "MacBook",
        &host_ed_pub,
        &host_x_pub,
        None,
        now - 60,
        now + 3600,
    )
    .unwrap();
    let mob_cert = issue_device_certificate(
        &identity_seed,
        "ios-dev-2",
        DeviceKind::Mobile,
        "iPhone",
        &mob_ed_pub,
        &mob_x_pub,
        None,
        now - 60,
        now + 3600,
    )
    .unwrap();
    let rev_list = issue_revocation_list(&identity_seed, 1, now - 60, now + 3600, vec![]).unwrap();
    let rev_json = serde_json::to_string(&rev_list).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_count = Arc::new(Mutex::new(0usize));
    let ws_count_srv = Arc::clone(&ws_count);

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut peek_buf = [0u8; 1024];
            let n = match stream.peek(&mut peek_buf).await {
                Ok(n) if n > 0 => n,
                _ => continue,
            };
            let head = String::from_utf8_lossy(&peek_buf[..n]);
            if head.starts_with("GET /v1/identity/revocations ") {
                let mut req_buf = vec![0u8; n];
                let _ = stream.read_exact(&mut req_buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    rev_json.len(),
                    rev_json
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
                continue;
            }

            let count = {
                let mut g = ws_count_srv.lock().unwrap();
                *g += 1;
                *g
            };
            let rev_c = rev_list.clone();
            let mob_c = mob_cert.clone();
            tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let (mut sink, mut src) = ws.split();
                let init = src.next().await.unwrap().unwrap().into_text().unwrap();
                let v: serde_json::Value = serde_json::from_str(&init).unwrap();
                let msg1 = STANDARD
                    .decode(v["handshake_init_b64"].as_str().unwrap())
                    .unwrap();
                let mut resp_hs = NoiseHandshake::new_responder(
                    &host_x_secret,
                    &mob_c,
                    &identity_pub,
                    RevocationPolicy::Enforced {
                        list: &rev_c,
                        min_version: 1,
                    },
                    now,
                    "host-mac-2:1",
                    1,
                )
                .unwrap();
                let _ = resp_hs.read_message(&msg1).unwrap();
                let msg2 = resp_hs.write_message(&[]).unwrap();
                sink.send(Message::Text(
                    serde_json::json!({
                        "type": "noise_ik_resp",
                        "stream_id": "host-mac-2:1",
                        "handshake_resp_b64": STANDARD.encode(&msg2),
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();

                // Deliberately go completely silent (half-open peer: never answer Ping!)
                tokio::time::sleep(Duration::from_secs(5)).await;
                let _ = count;
            });
            if *ws_count_srv.lock().unwrap() >= 2 {
                break;
            }
        }
    });

    let cb = Arc::new(RecordingCallback::default());
    let session = MobileTransportSession::start(
        MobileTransportConfig {
            relay_base_url: format!("ws://{addr}/v1/tunnel/ws"),
            device_id: "ios-dev-2".into(),
            ed25519_seed: Zeroizing::new(mob_ed_seed),
            local_x25519_secret: Zeroizing::new(mob_x_secret),
            identity_pub_ed25519: identity_pub,
            host_id: "host-mac-2".into(),
            remote_cert_json: serde_json::to_string(&host_cert).unwrap(),
            device_cert_json: None,
            initial_host_epoch: 1,
            initial_last_seq: 0,
            supervisor: SupervisorConfig {
                heartbeat_interval: Duration::from_millis(40),
                read_timeout: Duration::from_millis(120),
                handshake_timeout: Duration::from_secs(2),
                backoff_min: Duration::from_millis(25),
                backoff_max: Duration::from_millis(50),
            },
        },
        Arc::clone(&cb) as Arc<dyn MobileTransportCallback>,
    )
    .unwrap();

    // Wait for watchdog to detect half-open peer and open connection #2
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if *ws_count.lock().unwrap() >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watchdog did not recycle half-open socket in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(cb
        .errors
        .lock()
        .unwrap()
        .iter()
        .any(|e| e.contains("heartbeat_timeout")));

    session.close();
    let _ = tokio::time::timeout(Duration::from_secs(1), srv).await;
}
