//! Compatibility tests verifying that outbound JSON frames emitted by
//! `apps/mobile/src/client/wireAdapter.ts` deserialize cleanly into canonical
//! `waylode_protocol::wire::ControlPlaneEvent` variants.

use serde_json::json;
use waylode_protocol::wire::{ApprovalDecisionKind, ControlPlaneEvent};

#[test]
fn mobile_adapter_outbound_frames_deserialize_into_canonical_wire_events() {
    // 1. snapshot_resync_req (extra after_epoch/after_seq stripped, request_id added)
    let resync_json = json!({
        "type": "snapshot_resync_req",
        "request_id": "resync-mobile-1"
    });
    let resync: ControlPlaneEvent =
        serde_json::from_value(resync_json).expect("snapshot_resync_req must deserialize");
    assert_eq!(
        resync,
        ControlPlaneEvent::SnapshotResyncReq {
            request_id: "resync-mobile-1".into(),
        }
    );

    // 2. steering_confirm_req (nested under `req` with untouched SignedSteeringConfirm)
    let steer_json = json!({
        "type": "steering_confirm_req",
        "req": {
            "request_id": "req-steer-1",
            "session_key": "agy:repo:1",
            "expect_route": "queued_next_turn",
            "text": "Check failing test",
            "confirm_token": "tok-1",
            "signed": {
                "host_id": "host-mac-1",
                "session_key": "agy:repo:1",
                "request_id": "req-steer-1",
                "expect_route": "queued_next_turn",
                "text_sha256": "b".repeat(64),
                "issued_at": 1_700_000_010,
                "expires_at": 1_700_000_310,
                "nonce": "nonce-steer-1",
                "device_id": "ios-dev-1",
                "sig_p256_der_b64": "MEUCIQDsteeringSig=="
            }
        }
    });
    let steer: ControlPlaneEvent =
        serde_json::from_value(steer_json).expect("steering_confirm_req must deserialize");
    match steer {
        ControlPlaneEvent::SteeringConfirmReq { req } => {
            assert_eq!(req.request_id, "req-steer-1");
            assert_eq!(req.session_key, "agy:repo:1");
            assert_eq!(req.expect_route, "queued_next_turn");
            assert_eq!(req.confirm_token.as_deref(), Some("tok-1"));
            assert_eq!(
                req.signed.as_ref().map(|s| s.nonce.as_str()),
                Some("nonce-steer-1")
            );
        }
        other => panic!("expected SteeringConfirmReq, got {other:?}"),
    }

    // 3. pty_input (`audit_id` renamed to `consent_grant_id`)
    let pty_json = json!({
        "type": "pty_input",
        "session_key": "claude:repo:1",
        "consent_grant_id": "grant-audit-99",
        "data_b64": "bHMK"
    });
    let pty: ControlPlaneEvent =
        serde_json::from_value(pty_json).expect("pty_input must deserialize");
    assert_eq!(
        pty,
        ControlPlaneEvent::PtyInput {
            session_key: "claude:repo:1".into(),
            consent_grant_id: "grant-audit-99".into(),
            data_b64: "bHMK".into(),
        }
    );

    // 4. approval_decide (SignedApprovalDecision untouched)
    let approval_json = json!({
        "type": "approval_decide",
        "decision": {
            "host_id": "host-mac-1",
            "ticket_id": "tkt-wire-1",
            "input_sha256": "a".repeat(64),
            "decision": "allow_once",
            "nonce": "nonce-approval-1",
            "issued_at": 1_700_000_010,
            "expires_at": 1_700_000_310,
            "device_id": "ios-dev-1",
            "sig_p256_der_b64": "MEUCIQDapprovalSig=="
        }
    });
    let approval: ControlPlaneEvent =
        serde_json::from_value(approval_json).expect("approval_decide must deserialize");
    match approval {
        ControlPlaneEvent::ApprovalDecide { decision } => {
            assert_eq!(decision.ticket_id, "tkt-wire-1");
            assert_eq!(decision.decision, ApprovalDecisionKind::AllowOnce);
        }
        other => panic!("expected ApprovalDecide, got {other:?}"),
    }
}
