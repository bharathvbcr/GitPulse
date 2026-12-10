//! Integration tests for remote spend telemetry, signed session stop,
//! emergency kill-all, and breaker policy updates.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use tempfile::TempDir;
use waylode_lib::insights::spend::{
    load_breaker_config_in_dir, nano_to_usd, SessionSpendRow, SpendBreakerConfig,
    SpendBreakerStatus, SpendSummary,
};
use waylode_lib::remote::pty_gate::PtyInputGate;
use waylode_lib::remote::revocations::RevocationCache;
use waylode_lib::remote::spend_control::{
    handle_breaker_policy_update_req, handle_emergency_stop_all_req, handle_session_stop_req,
    SessionStopController, SpendControlGate, SpendTelemetryWatcher,
};
use waylode_lib::remote::tunnel::{HostNoiseManager, NoiseHandshake};
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_breaker_policy_update_req_software, sign_emergency_stop_all_req_software,
    sign_session_stop_req_software, x25519_public_from_secret,
};
use waylode_protocol::wire::{
    DeviceCertificate, DeviceKind, SessionStopResult, StopOutcome, WakePushKind,
    MAX_SPEND_CAP_NANO_USD,
};

struct MockStopController {
    stopped_sessions: Mutex<Vec<String>>,
    stop_all_calls: AtomicUsize,
}

impl MockStopController {
    fn new() -> Self {
        Self {
            stopped_sessions: Mutex::new(Vec::new()),
            stop_all_calls: AtomicUsize::new(0),
        }
    }
}

impl SessionStopController for MockStopController {
    fn stop_session<'a>(
        &'a self,
        session_key: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionStopResult> + Send + 'a>> {
        Box::pin(async move {
            self.stopped_sessions
                .lock()
                .unwrap()
                .push(session_key.to_string());
            SessionStopResult {
                session_key: session_key.to_string(),
                harness: "mavi".to_string(),
                outcome: StopOutcome::Stopped,
                detail: None,
            }
        })
    }

    fn stop_all<'a>(&'a self) -> Pin<Box<dyn Future<Output = Vec<SessionStopResult>> + Send + 'a>> {
        Box::pin(async move {
            self.stop_all_calls.fetch_add(1, Ordering::SeqCst);
            vec![
                SessionStopResult {
                    session_key: "mavi:1".to_string(),
                    harness: "mavi".to_string(),
                    outcome: StopOutcome::Stopped,
                    detail: None,
                },
                SessionStopResult {
                    session_key: "codex:thr-1".to_string(),
                    harness: "codex".to_string(),
                    outcome: StopOutcome::Stopped,
                    detail: Some("Interrupted Codex thread thr-1".to_string()),
                },
            ]
        })
    }
}

fn kat_p256_keypair() -> ([u8; 32], Vec<u8>) {
    let secret = [0x66u8; 32];
    let pub_sec1 = base64::engine::general_purpose::STANDARD
        .decode("Awu7xei8hL0z0dPOA/+smnR/TBmT/dsuyTpBFqhvAip3")
        .expect("decode kat p256 sec1");
    (secret, pub_sec1)
}

fn test_fixtures(now: i64) -> ([u8; 32], [u8; 32], DeviceCertificate, RevocationCache) {
    let id_seed = [0x11u8; 32];
    let id_pub = ed25519_public_from_secret(&id_seed);
    let (p256_secret, p256_pub_sec1) = kat_p256_keypair();
    let mob_ed_pub = ed25519_public_from_secret(&[0x22u8; 32]);
    let mob_x_pub = x25519_public_from_secret(&[0x33u8; 32]);

    let cert = issue_device_certificate(
        &id_seed,
        "mob-ios-1",
        DeviceKind::Mobile,
        "iPhone",
        &mob_ed_pub,
        &mob_x_pub,
        Some(&p256_pub_sec1),
        now - 60,
        now + 3600,
    )
    .unwrap();
    let rev_list = issue_revocation_list(&id_seed, 1, now - 60, now + 3600, vec![]).unwrap();
    let mut rev_cache = RevocationCache::new(id_pub, Duration::from_secs(300));
    rev_cache.update(rev_list, now).unwrap();
    (id_seed, p256_secret, cert, rev_cache)
}

fn sample_spend_summary(today_nano: u64, tripped: bool) -> SpendSummary {
    SpendSummary {
        repo_path: "/tmp/repo".to_string(),
        period_ym: "2026-12".to_string(),
        pricing_source: "embedded".to_string(),
        today_cost_usd: nano_to_usd(today_nano),
        today_cost_nano_usd: today_nano,
        month_cost_usd: nano_to_usd(today_nano),
        month_cost_nano_usd: today_nano,
        total_input_tokens: 1000,
        total_output_tokens: 500,
        total_cache_read_tokens: 0,
        total_cache_creation_tokens: 0,
        sessions: vec![SessionSpendRow {
            session_id: "mavi:1".to_string(),
            agent_kind: "claude".to_string(),
            model: "claude-sonnet-4-6".to_string(),
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: nano_to_usd(today_nano),
            cost_nano_usd: today_nano,
            tripped,
        }],
        breakers: SpendBreakerConfig::default(),
        breaker_status: SpendBreakerStatus {
            armed: true,
            tripped,
            daily_tripped: tripped,
            tripped_sessions: if tripped {
                vec!["mavi:1".to_string()]
            } else {
                vec![]
            },
            reason: if tripped {
                Some("Daily AI spend cap reached".to_string())
            } else {
                None
            },
        },
    }
}

#[tokio::test]
async fn spend_control_stop_kill_all_audit_and_fail_closed() {
    let now = 1_700_000_000;
    let (id_seed, p256_secret, cert, mut rev_cache) = test_fixtures(now);
    let gate = SpendControlGate::new("host-mac-1");
    let controller = MockStopController::new();

    let stop_req = sign_session_stop_req_software(
        &p256_secret,
        "mob-ios-1",
        "host-mac-1",
        "req-stop-1",
        "mavi:1",
        Some("looping"),
        "nonce-stop-1",
        now - 5,
        now + 60,
    )
    .unwrap();
    let ack =
        handle_session_stop_req(&gate, &controller, &stop_req, Some(&cert), &rev_cache, now).await;
    assert_eq!(ack.result.outcome, StopOutcome::Stopped);

    // Replayed nonce fails closed
    let replay_ack =
        handle_session_stop_req(&gate, &controller, &stop_req, Some(&cert), &rev_cache, now).await;
    assert_eq!(replay_ack.result.outcome, StopOutcome::Rejected);
    assert_eq!(controller.stopped_sessions.lock().unwrap().len(), 1);

    // Emergency kill-all halts all Mavi + Codex sessions
    let kill_req = sign_emergency_stop_all_req_software(
        &p256_secret,
        "mob-ios-1",
        "host-mac-1",
        "req-kill-1",
        Some("runaway spend"),
        "nonce-kill-1",
        now - 5,
        now + 60,
    )
    .unwrap();
    let kill_ack =
        handle_emergency_stop_all_req(&gate, &controller, &kill_req, Some(&cert), &rev_cache, now)
            .await;
    assert!(kill_ack.accepted);
    assert_eq!(kill_ack.results.len(), 2);
    assert_eq!(controller.stop_all_calls.load(Ordering::SeqCst), 1);

    // Revoked device fails closed
    let revoked_list = issue_revocation_list(
        &id_seed,
        2,
        now - 60,
        now + 3600,
        vec!["mob-ios-1".to_string()],
    )
    .unwrap();
    rev_cache.update(revoked_list, now).unwrap();
    let kill_req_2 = sign_emergency_stop_all_req_software(
        &p256_secret,
        "mob-ios-1",
        "host-mac-1",
        "req-kill-2",
        None,
        "nonce-kill-2",
        now - 5,
        now + 60,
    )
    .unwrap();
    let revoked_ack = handle_emergency_stop_all_req(
        &gate,
        &controller,
        &kill_req_2,
        Some(&cert),
        &rev_cache,
        now,
    )
    .await;
    assert!(!revoked_ack.accepted);
    assert_eq!(controller.stop_all_calls.load(Ordering::SeqCst), 1);

    // PTY RCE boundary remains strictly read-only (zero PTY grants)
    let pty_gate = PtyInputGate::default_readonly("host-mac-1");
    assert!(!pty_gate.is_entitled());
}

#[test]
fn spend_control_breaker_policy_and_watcher_throttle_e2e() {
    let now = 1_700_000_000;
    let (_id_seed, p256_secret, cert, rev_cache) = test_fixtures(now);
    let gate = SpendControlGate::new("host-mac-1");
    let tmp = TempDir::new().unwrap();
    let summary = sample_spend_summary(10_000_000_000, false);

    // Out-of-bounds caps fail closed without writing disk
    let bad_req = sign_breaker_policy_update_req_software(
        &p256_secret,
        "mob-ios-1",
        "host-mac-1",
        "req-bad",
        true,
        Some(MAX_SPEND_CAP_NANO_USD + 1),
        Some(5_000_000_000),
        "nonce-bad",
        now - 5,
        now + 60,
    )
    .unwrap();
    let bad_ack = handle_breaker_policy_update_req(
        &gate,
        tmp.path(),
        &bad_req,
        Some(&cert),
        &rev_cache,
        Some(&summary),
        now,
    );
    assert!(!bad_ack.accepted);
    assert!(!tmp.path().join("spend-breakers.json").exists());

    // Valid policy validates, persists, and returns updated breaker status
    let ok_req = sign_breaker_policy_update_req_software(
        &p256_secret,
        "mob-ios-1",
        "host-mac-1",
        "req-ok",
        true,
        Some(40_000_000_000),
        Some(8_000_000_000),
        "nonce-ok",
        now - 5,
        now + 60,
    )
    .unwrap();
    let ok_ack = handle_breaker_policy_update_req(
        &gate,
        tmp.path(),
        &ok_req,
        Some(&cert),
        &rev_cache,
        Some(&summary),
        now,
    );
    assert!(ok_ack.accepted);
    assert!(ok_ack.breaker_status.as_ref().is_some_and(|s| s.tripped));
    let persisted = load_breaker_config_in_dir(Some(tmp.path()));
    assert_eq!(persisted.daily_cap_usd, Some(40.0));
    assert_eq!(persisted.session_cap_usd, Some(8.0));

    // Watcher throttles broadcasts and emits SpendAlert wake push on trip
    let mob_x_secret = [0x33u8; 32];
    let host_x_secret = [0x44u8; 32];
    let host_x_pub = x25519_public_from_secret(&host_x_secret);
    let mut host_mgr = HostNoiseManager::new("host-mac-1", 1);
    let mut init_hs = NoiseHandshake::new_initiator_pinned(
        &mob_x_secret,
        &host_x_pub,
        &host_mgr.stream_id(),
        host_mgr.host_epoch(),
    )
    .unwrap();
    let msg1 = init_hs.write_message(&[]).unwrap();
    let msg2 = host_mgr
        .accept_mobile(&host_x_secret, &cert, &rev_cache, &msg1, now)
        .unwrap();
    let _ = init_hs.read_message(&msg2).unwrap();

    let mut watcher = SpendTelemetryWatcher::new(Duration::from_secs(5));
    let t0 = now * 1000;
    let e1 = watcher
        .sample_and_maybe_broadcast(
            &sample_spend_summary(2_000_000_000, false),
            &mut host_mgr,
            t0,
            false,
        )
        .unwrap();
    assert_eq!(e1.outer_frames.len(), 1);
    assert!(e1.spend_alert_wake.is_none());

    let e2 = watcher
        .sample_and_maybe_broadcast(
            &sample_spend_summary(3_000_000_000, false),
            &mut host_mgr,
            t0 + 1_000,
            false,
        )
        .unwrap();
    assert!(e2.outer_frames.is_empty());

    let e3 = watcher
        .sample_and_maybe_broadcast(
            &sample_spend_summary(26_000_000_000, true),
            &mut host_mgr,
            t0 + 2_000,
            false,
        )
        .unwrap();
    assert_eq!(e3.outer_frames.len(), 1);
    let wake = e3.spend_alert_wake.expect("SpendAlert wake push emitted");
    assert_eq!(wake.kind, WakePushKind::SpendAlert);
    assert!(wake.preview_ct_b64.is_none());
}
