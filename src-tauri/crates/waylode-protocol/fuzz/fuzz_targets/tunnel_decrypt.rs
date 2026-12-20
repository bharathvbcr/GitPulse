#![no_main]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A responder TunnelSession decrypts arbitrary frames after a real handshake.
//! The input is a script of steps `(tag, len, bytes)`: raw bytes are delivered as
//! they are, genuine frames come from the peer session (optionally tampered,
//! replayed or held back and delivered out of order). Invariants: no panic; a
//! rejected frame never moves the replay window; a genuine frame is accepted
//! exactly once; an in-window reordered frame is still accepted.

use libfuzzer_sys::fuzz_target;
use waylode_protocol::ProtocolError;
use waylode_protocol_fuzz::established;

const MAX_STEPS: usize = 48;

fuzz_target!(|data: &[u8]| {
    let (mut peer, mut host) = established();
    let mut rest = data;
    let mut held: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut high = host.recv_high_water();

    for _ in 0..MAX_STEPS {
        let [tag, len, tail @ ..] = rest else { break };
        let take = usize::from(*len).min(tail.len());
        let (chunk, next) = tail.split_at(take);
        rest = next;

        if tag & 1 == 0 {
            let res = host.decrypt(chunk);
            if res.is_err() {
                assert_eq!(
                    host.recv_high_water(),
                    high,
                    "a rejected frame moved the window"
                );
            }
            high = host.recv_high_water();
            continue;
        }

        let mut frame = peer.encrypt(chunk).expect("peer encrypts");
        if tag & 0x40 != 0 {
            held.push((frame, chunk.to_vec()));
            continue;
        }
        if tag & 2 != 0 {
            let at = usize::from(tag >> 2) % frame.len();
            frame[at] ^= 0x80;
            assert!(
                host.decrypt(&frame).is_err(),
                "a tampered frame was accepted"
            );
            assert_eq!(
                host.recv_high_water(),
                high,
                "a tampered frame moved the window"
            );
            continue;
        }
        let plain = host
            .decrypt(&frame)
            .expect("a genuine in-order frame is accepted");
        assert_eq!(&plain[..], chunk, "plaintext changed");
        assert!(host.recv_high_water() >= high, "high water went backwards");
        high = host.recv_high_water();
        if tag & 0x80 != 0 {
            assert!(
                matches!(
                    host.decrypt(&frame),
                    Err(ProtocolError::ReplayDetected { .. })
                ),
                "a replayed frame was not rejected as a replay"
            );
        }
    }

    // Frames held back arrive late, newest first: still inside the 1024 window.
    for (frame, plain) in held.iter().rev() {
        let got = host
            .decrypt(frame)
            .expect("an in-window reordered frame is accepted");
        assert_eq!(&got[..], &plain[..], "reordered plaintext changed");
        assert!(
            matches!(
                host.decrypt(frame),
                Err(ProtocolError::ReplayDetected { .. })
            ),
            "a reordered frame was accepted twice"
        );
    }
});
