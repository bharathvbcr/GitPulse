#![no_main]

//! Canonical JSON and signing-byte construction over arbitrary text. None of it
//! may panic, and canonical output must be a fixed point of canonicalization.

use libfuzzer_sys::fuzz_target;
use waylode_protocol::canonical::{
    approval_signing_bytes, canonical_json_from_str, canonical_tool_input_bytes, hex_decode,
    hex_encode, input_sha256_hex, parse_canonical_json_value, steering_signing_bytes,
    steering_text_sha256_hex,
};
use waylode_protocol::wire::ApprovalDecisionKind;
use waylode_protocol_fuzz::fields;

fn timestamp(data: &[u8], at: usize) -> i64 {
    let mut raw = [0u8; 8];
    for (slot, byte) in raw.iter_mut().zip(data.iter().skip(at)) {
        *slot = *byte;
    }
    i64::from_le_bytes(raw)
}

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(bytes) = canonical_json_from_str(text) {
            let again = canonical_json_from_str(
                std::str::from_utf8(&bytes).expect("canonical output is UTF-8"),
            )
            .expect("canonical output parses again");
            assert_eq!(again, bytes, "canonicalization is not idempotent");
        }
        let _ = parse_canonical_json_value(text);
        let _ = hex_decode::<4>(text);
        let _ = hex_decode::<32>(text);
        let _ = steering_text_sha256_hex(text);
    }
    if let Ok(raw) = <[u8; 8]>::try_from(&data[..data.len().min(8)]) {
        assert_eq!(
            hex_decode::<8>(&hex_encode(&raw)).expect("hex round trip"),
            raw
        );
    }

    let f = fields(data, 8);
    let kind = match data.len() % 3 {
        0 => ApprovalDecisionKind::AllowOnce,
        1 => ApprovalDecisionKind::Deny,
        _ => ApprovalDecisionKind::DenyAndInterrupt,
    };
    let (issued, expires) = (timestamp(data, 0), timestamp(data, 8));
    let step_up_confirmed = data.first().is_some_and(|b| b & 1 == 1);
    let _ = approval_signing_bytes(
        &f[0],
        &f[1],
        &f[2],
        kind,
        &f[3],
        issued,
        expires,
        step_up_confirmed,
    );
    let _ = steering_signing_bytes(&f[0], &f[1], &f[2], &f[3], &f[4], &f[5], issued, expires);
    if let Ok(value) = serde_json::from_str(&f[2]) {
        let _ = canonical_tool_input_bytes(&f[0], &value, &f[1]);
        let _ = input_sha256_hex(&f[0], &value, &f[1]);
    }
});
