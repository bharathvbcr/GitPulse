#![no_main]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every wire type is decoded from untrusted bytes by serde_json. Decoding must
//! never panic, and anything that decodes must survive an encode/decode round trip.

use libfuzzer_sys::fuzz_target;
use serde::{de::DeserializeOwned, Serialize};
use std::fmt::Debug;
use waylode_protocol::wire::{
    ApprovalResolvedEvent, ApprovalTicket, ControlPlaneEvent, DeviceCertificate, OuterFrame,
    SessionSnapshot, SignedApprovalDecision, SignedRevocationList, SignedSteeringConfirm,
    SteeringConfirmReq, SteeringConfirmResp, SteeringPreviewReq, SteeringPreviewResp,
    WakePushFrame,
};

fn round_trips<T: DeserializeOwned + Serialize + PartialEq + Debug>(data: &[u8]) {
    if let Ok(first) = serde_json::from_slice::<T>(data) {
        let encoded = serde_json::to_vec(&first).expect("a decoded value encodes");
        let second: T = serde_json::from_slice(&encoded).expect("an encoded value decodes");
        assert_eq!(first, second, "round trip changed the value");
    }
}

fuzz_target!(|data: &[u8]| {
    round_trips::<OuterFrame>(data);
    round_trips::<WakePushFrame>(data);
    round_trips::<ControlPlaneEvent>(data);
    round_trips::<SessionSnapshot>(data);
    round_trips::<ApprovalTicket>(data);
    round_trips::<ApprovalResolvedEvent>(data);
    round_trips::<SignedApprovalDecision>(data);
    round_trips::<SteeringPreviewReq>(data);
    round_trips::<SteeringPreviewResp>(data);
    round_trips::<SteeringConfirmReq>(data);
    round_trips::<SteeringConfirmResp>(data);
    round_trips::<SignedSteeringConfirm>(data);
    round_trips::<DeviceCertificate>(data);
    round_trips::<SignedRevocationList>(data);
});
