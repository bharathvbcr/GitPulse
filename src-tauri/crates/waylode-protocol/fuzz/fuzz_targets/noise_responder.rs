#![no_main]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A Noise IK responder reads an attacker-chosen first message. It must never
//! panic; a failure other than the pre-check length refusal poisons the handshake
//! (a later read reports "already failed"), and the length refusal leaves it usable.

use libfuzzer_sys::fuzz_target;
use waylode_protocol::{crypto::NoiseHandshake, ProtocolError};
use waylode_protocol_fuzz::{genuine_msg1, patch, responder};

fn already_failed(r: &Result<Vec<u8>, ProtocolError>) -> bool {
    matches!(r, Err(ProtocolError::Noise(m)) if m.contains("already failed"))
}

fn check(mut hs: NoiseHandshake, msg: &[u8]) {
    let first = hs.read_message(msg);
    match &first {
        Ok(payload) => assert!(payload.is_empty(), "handshake payloads are empty"),
        Err(ProtocolError::TooLarge(_)) => {
            // Refused before the state was touched: the genuine message still reads.
            hs.read_message(genuine_msg1())
                .expect("an oversized message must not poison the handshake");
        }
        Err(_) => {
            assert!(
                already_failed(&hs.read_message(msg)),
                "second read after failure"
            );
            assert!(
                already_failed(&hs.read_message(genuine_msg1())),
                "even a genuine msg1 is refused after a failure"
            );
            assert!(hs.write_message(&[]).is_err(), "write after failure");
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((mode, rest)) = data.split_first() else {
        return;
    };
    if mode & 1 == 0 {
        check(responder(), rest);
    } else {
        check(responder(), &patch(genuine_msg1(), rest));
    }
});
