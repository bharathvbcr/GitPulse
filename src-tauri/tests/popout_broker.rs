use std::time::{Duration, Instant};
use waylode_lib::popout::{
    DiffPopoutPayload, PopoutBroker, PopoutDescriptor, TerminalPopoutPayload, TransferLeaseRequest,
    DEFAULT_TRANSFER_LEASE_TTL,
};

fn sample_diff() -> PopoutDescriptor {
    PopoutDescriptor::Diff(DiffPopoutPayload {
        repo_path: "/repo/app".into(),
        selection_kind: "file".into(),
        file_path: Some("src/main.rs".into()),
        is_staged: true,
        commit_id: None,
        compare_base: None,
        view_mode: "split".into(),
        follow_main: true,
    })
}

fn sample_terminal() -> PopoutDescriptor {
    PopoutDescriptor::Terminal(TerminalPopoutPayload {
        repo_path: "/repo/app".into(),
        session_id: "term-42".into(),
        launcher: "claude".into(),
        title: Some("Claude Code".into()),
        source_window_label: "main".into(),
    })
}

fn lease_req(popout_id: &str, session_id: &str) -> TransferLeaseRequest {
    TransferLeaseRequest {
        popout_id: popout_id.into(),
        session_id: session_id.into(),
        source_window_label: "main".into(),
        repo_path: "/repo/app".into(),
        launcher: "shell".into(),
        title: Some("zsh".into()),
    }
}

#[test]
fn popout_broker_registers_and_claims_single_use() {
    let broker = PopoutBroker::new();
    let now = Instant::now();

    let diff_id = broker.register_at(sample_diff(), now);
    assert_eq!(diff_id.len(), 36);
    assert_eq!(
        broker.claim_at(&diff_id, now + Duration::from_secs(1)),
        Some(sample_diff())
    );
    // Single-use claim semantics: second claim returns None.
    assert_eq!(
        broker.claim_at(&diff_id, now + Duration::from_secs(1)),
        None
    );

    let term_id = broker.register_at(sample_terminal(), now);
    assert_eq!(
        broker.claim_at(&term_id, now + Duration::from_secs(1)),
        Some(sample_terminal())
    );
}

#[test]
fn popout_broker_sweeps_expired_unclaimed_descriptors() {
    let broker = PopoutBroker::with_ttls(Duration::from_secs(10), DEFAULT_TRANSFER_LEASE_TTL);
    let t0 = Instant::now();

    let stale_id = broker.register_at(sample_diff(), t0);
    let fresh_id = broker.register_at(sample_terminal(), t0 + Duration::from_secs(11));

    assert_eq!(
        broker.claim_at(&stale_id, t0 + Duration::from_secs(11)),
        None
    );
    assert_eq!(
        broker.claim_at(&fresh_id, t0 + Duration::from_secs(11)),
        Some(sample_terminal())
    );
}

#[test]
fn popout_broker_enforces_transfer_lease_exclusivity() {
    let broker = PopoutBroker::new();
    let t0 = Instant::now();

    let lease = broker
        .prepare_transfer_lease_at(lease_req("pop-1", "term-99"), t0)
        .expect("first lease should succeed");
    assert_eq!(lease.session_id, "term-99");
    assert!(broker.has_active_lease_at("term-99", t0 + Duration::from_secs(1)));

    // Second transfer lease for same session is rejected.
    assert!(broker
        .prepare_transfer_lease_at(lease_req("pop-2", "term-99"), t0)
        .is_err());

    // Mismatched popout_id or session_id is rejected.
    assert!(broker
        .validate_transfer_lease_at("pop-wrong", "term-99", t0 + Duration::from_secs(1))
        .is_err());
    assert!(broker
        .validate_transfer_lease_at("pop-1", "term-wrong", t0 + Duration::from_secs(1))
        .is_err());

    // Matching claim validates and consumes.
    assert!(broker
        .validate_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
        .is_ok());
    let consumed = broker
        .consume_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
        .expect("consume should succeed");
    assert_eq!(consumed.popout_id, "pop-1");
    assert!(!broker.has_active_lease_at("term-99", t0 + Duration::from_secs(2)));
    assert!(broker
        .consume_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
        .is_err());
}

#[test]
fn popout_broker_expires_transfer_lease_after_five_seconds_for_rollback() {
    let broker = PopoutBroker::new();
    assert_eq!(broker.lease_ttl(), Duration::from_secs(5));
    let t0 = Instant::now();

    broker
        .prepare_transfer_lease_at(lease_req("pop-expire", "term-7"), t0)
        .expect("prepare should succeed");

    let before = t0 + Duration::from_millis(4900);
    assert!(broker.expire_lease_if_due("pop-expire", before).is_none());
    assert!(broker.has_active_lease_at("term-7", before));

    let at_expiry = t0 + Duration::from_secs(5);
    let expired = broker
        .expire_lease_if_due("pop-expire", at_expiry)
        .expect("lease should expire at 5s");
    assert_eq!(expired.session_id, "term-7");
    assert_eq!(expired.source_window_label, "main");
    assert!(!broker.has_active_lease_at("term-7", at_expiry));
    assert!(broker
        .validate_transfer_lease_at("pop-expire", "term-7", at_expiry)
        .is_err());
    assert!(broker
        .prepare_transfer_lease_at(lease_req("pop-retry", "term-7"), at_expiry)
        .is_ok());
}
