#![no_main]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The signed-approval and signed-steering verifiers take JSON text from the
//! network. They must never panic, and they must accept nothing but the genuine
//! documents: whenever a verifier returns Ok, every document it was handed must
//! decode to exactly the value that was signed.

use libfuzzer_sys::fuzz_target;
use waylode_protocol::uniffi_api::{verify_approval_decision, verify_steering_confirm};
use waylode_protocol::wire::{
    DeviceCertificate, SignedApprovalDecision, SignedRevocationList, SignedSteeringConfirm,
};
use waylode_protocol_fuzz::{fields, fixture, patch, NOW};

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

fn assert_genuine_cert_and_list(cert: &str, list: &str) {
    let f = fixture();
    let cert: DeviceCertificate = serde_json::from_str(cert).expect("verified cert decodes");
    let list: SignedRevocationList = serde_json::from_str(list).expect("verified list decodes");
    assert_eq!(cert, f.cert, "verified a certificate that was not issued");
    assert_eq!(
        list, f.revocations,
        "verified with a revocation list that was not issued"
    );
}

fuzz_target!(|data: &[u8]| {
    let Some((mode, rest)) = data.split_first() else {
        return;
    };
    let f = fixture();

    // Mode bit 0 picks raw text or near-genuine documents, bit 1 picks the verifier.
    let (doc, cert, list) = if mode & 1 == 0 {
        let p = fields(rest, 3);
        (p[0].clone(), p[1].clone(), p[2].clone())
    } else {
        let third = rest.len() / 3;
        let (a, bc) = rest.split_at(third);
        let (b, c) = bc.split_at(third);
        let genuine_doc = if mode & 2 == 0 {
            f.decision_json()
        } else {
            f.steering_json()
        };
        (
            text(patch(&genuine_doc, a)),
            text(patch(&f.cert_json(), b)),
            text(patch(&f.revocations_json(), c)),
        )
    };

    if mode & 2 == 0 {
        let res = verify_approval_decision(
            &doc,
            &cert,
            &f.identity_pub,
            "dev_host_01",
            "tkt_1",
            &f.input_sha256,
            &list,
            0,
            NOW,
        );
        if res.is_ok() {
            let got: SignedApprovalDecision =
                serde_json::from_str(&doc).expect("verified decision decodes");
            assert_eq!(got, f.decision, "verified a decision that was not signed");
            assert_genuine_cert_and_list(&cert, &list);
        }
    } else {
        let res = verify_steering_confirm(
            &doc,
            f.steering_text,
            &cert,
            &f.identity_pub,
            "dev_host_01",
            "session_1",
            "req_1",
            "route_1",
            &list,
            0,
            NOW,
        );
        if res.is_ok() {
            let got: SignedSteeringConfirm =
                serde_json::from_str(&doc).expect("verified steering decodes");
            assert_eq!(got, f.steering, "verified steering that was not signed");
            assert_genuine_cert_and_list(&cert, &list);
        }
    }
});
