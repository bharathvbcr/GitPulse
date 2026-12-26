// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-language wire contract tests ensuring the shared JSON fixture consumed
//! by `@waylode/core` and `apps/mobile` deserializes cleanly into and round-trips
//! identically with `waylode_protocol::wire::ControlPlaneEvent` and `OuterFrame`.

use serde_json::Value;
use waylode_protocol::wire::{ControlPlaneEvent, FrameClass, OuterFrame, GPTF_VERSION};

const CONTRACT_JSON: &str = include_str!("fixtures/wire_contract_v1.json");

#[test]
fn shared_wire_contract_handshake_outer_frames_round_trip() {
    let root: Value = serde_json::from_str(CONTRACT_JSON).expect("parse wire_contract_v1.json");
    let hs = root["handshake_frames"]
        .as_object()
        .expect("handshake_frames object");

    for key in ["msg1", "msg2"] {
        let raw = hs.get(key).unwrap_or_else(|| panic!("missing {key}"));
        let frame: OuterFrame =
            serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{key}: {e}"));
        assert_eq!(frame.v, GPTF_VERSION);
        assert_eq!(frame.class, FrameClass::Control);
        assert_eq!(frame.seq, 0);
        let round_trip: Value = serde_json::to_value(&frame).expect("serialize OuterFrame");
        assert_eq!(&round_trip, raw, "OuterFrame {key} drifted from wire.rs");
    }
}

#[test]
fn shared_wire_contract_all_control_plane_events_round_trip() {
    let root: Value = serde_json::from_str(CONTRACT_JSON).expect("parse wire_contract_v1.json");
    let events = root["events"].as_object().expect("events object");

    let expected_variants = [
        "inbox_snapshot",
        "session_delta",
        "approval_created",
        "approval_decide",
        "approval_resolved",
        "steering_preview_req",
        "steering_preview_resp",
        "steering_confirm_req",
        "steering_confirm_resp",
        "steering_expired",
        "cursor_gap",
        "snapshot_resync_req",
        "pty_output",
        "pty_input",
        "pty_consent_granted",
        "pty_consent_revoked",
        "revocation_list_update",
        "ping",
        "pong",
    ];

    for name in expected_variants {
        let raw = events
            .get(name)
            .unwrap_or_else(|| panic!("missing event variant {name} in wire_contract_v1.json"));
        let decoded: ControlPlaneEvent =
            serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let reencoded = serde_json::to_value(&decoded).expect("re-encode ControlPlaneEvent");
        assert_eq!(
            &reencoded, raw,
            "ControlPlaneEvent::{name} JSON drifted from waylode_protocol::wire"
        );
    }
}
