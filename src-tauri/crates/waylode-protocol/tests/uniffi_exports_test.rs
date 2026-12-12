//! Integration tests for UniFFI-exported iOS Swift surface (`uniffi-bridge` feature).

#![cfg(feature = "uniffi-bridge")]

use p256::ecdsa::SigningKey as P256SigningKey;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_approval_decision_software, x25519_public_from_secret,
};
use waylode_protocol::uniffi_api::uniffi_exports;
use waylode_protocol::wire::{ApprovalDecisionKind, DeviceKind};

const NOW: i64 = 1_800_000_000;
const IDENTITY_SEED: [u8; 32] = [0x11; 32];
const HOST_ED_SEED: [u8; 32] = [0x22; 32];
const HOST_X_SECRET: [u8; 32] = [0x33; 32];
const MOBILE_ED_SEED: [u8; 32] = [0x44; 32];
const MOBILE_X_SECRET: [u8; 32] = [0x55; 32];
const MOBILE_P256_SECRET: [u8; 32] = [0x66; 32];

fn random_test_nonce() -> String {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).expect("os rng");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn uniffi_exports_full_crypto_and_tunnel_roundtrip() {
    let identity_pub = ed25519_public_from_secret(&IDENTITY_SEED);
    let p256_sk = P256SigningKey::from_bytes((&MOBILE_P256_SECRET).into()).expect("p256 key");
    let p256_pub = p256_sk
        .verifying_key()
        .to_sec1_point(true)
        .as_bytes()
        .to_vec();

    let host_cert = issue_device_certificate(
        &IDENTITY_SEED,
        "dev_host_01",
        DeviceKind::Desktop,
        "MacBook Pro",
        &ed25519_public_from_secret(&HOST_ED_SEED),
        &x25519_public_from_secret(&HOST_X_SECRET),
        None,
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("host cert");

    let mobile_cert = issue_device_certificate(
        &IDENTITY_SEED,
        "dev_mobile_01",
        DeviceKind::Mobile,
        "iPhone 17 Pro",
        &ed25519_public_from_secret(&MOBILE_ED_SEED),
        &x25519_public_from_secret(&MOBILE_X_SECRET),
        Some(&p256_pub),
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("mobile cert");

    let rev_list = issue_revocation_list(&IDENTITY_SEED, 1, NOW - 60, NOW + 86_400, vec![])
        .expect("revocation list");

    // Canonical hash & render
    let hash = uniffi_exports::hash_canonical(
        "Bash".to_string(),
        r#"{"b":2,"a":1}"#.to_string(),
        "/repo".to_string(),
    )
    .expect("hash_canonical");
    assert_eq!(
        hash,
        "053c3e56b16631930d9b0af328cbacbff92c3b04090e4acc092691a16efdb957"
    );

    let rendered = uniffi_exports::render_canonical_tool_input(
        "Bash".to_string(),
        r#"{"b":2,"a":1}"#.to_string(),
        "/repo".to_string(),
    )
    .expect("render_canonical_tool_input");
    assert_eq!(
        rendered,
        r#"{"cwd":"/repo","tool_input":{"a":1,"b":2},"tool_name":"Bash"}"#
    );

    // Approval signing bytes & verification
    let approval_nonce = random_test_nonce();
    let signing_bytes = uniffi_exports::build_approval_signing_bytes(
        "dev_host_01".to_string(),
        "tkt-1".to_string(),
        hash.clone(),
        ApprovalDecisionKind::AllowOnce,
        approval_nonce.clone(),
        NOW,
        NOW + 300,
    )
    .expect("build_approval_signing_bytes");
    assert!(!signing_bytes.is_empty());

    let signed = sign_approval_decision_software(
        &MOBILE_P256_SECRET,
        "dev_mobile_01",
        "dev_host_01",
        "tkt-1",
        &hash,
        ApprovalDecisionKind::AllowOnce,
        &approval_nonce,
        NOW,
        NOW + 300,
    )
    .expect("sign_approval_decision_software");

    let verdict = uniffi_exports::verify_approval_decision(
        serde_json::to_string(&signed).unwrap(),
        serde_json::to_string(&mobile_cert).unwrap(),
        identity_pub.to_vec(),
        "dev_host_01".to_string(),
        "tkt-1".to_string(),
        hash,
        serde_json::to_string(&rev_list).unwrap(),
        1,
        NOW + 10,
    )
    .expect("verify_approval_decision");
    assert_eq!(verdict, ApprovalDecisionKind::AllowOnce);

    // Steering hash & signing bytes
    let steer_hash = uniffi_exports::hash_steering_text("run cargo test".to_string());
    assert_eq!(
        steer_hash,
        "ff48aab21fbaa06b555873e714080e573e4a1d9638382fbe8e334d6cc541f8fb"
    );
    let steering_nonce = random_test_nonce();
    let steer_bytes = uniffi_exports::build_steering_signing_bytes(
        "dev_host_01".to_string(),
        "sess-1".to_string(),
        "req-1".to_string(),
        "peer_inbox".to_string(),
        steer_hash,
        steering_nonce,
        NOW,
        NOW + 300,
    )
    .expect("build_steering_signing_bytes");
    assert!(!steer_bytes.is_empty());

    // Relay request signing
    let headers = uniffi_exports::sign_relay_request(
        "dev_mobile_01".to_string(),
        MOBILE_ED_SEED.to_vec(),
        "POST".to_string(),
        "/v1/tunnel/ws".to_string(),
        NOW * 1000,
        b"hello".to_vec(),
    )
    .expect("sign_relay_request");
    assert_eq!(headers.device_id, "dev_mobile_01");
    assert_eq!(headers.timestamp_ms, NOW * 1000);
    assert!(!headers.signature_b64.is_empty());

    // Preview seal + open
    let sealed = uniffi_exports::seal_preview(
        "dev_host_01".to_string(),
        HOST_ED_SEED.to_vec(),
        x25519_public_from_secret(&MOBILE_X_SECRET).to_vec(),
        br#"{"title":"Approve Bash"}"#.to_vec(),
    )
    .expect("seal_preview");
    let opened = uniffi_exports::open_preview(
        sealed,
        MOBILE_X_SECRET.to_vec(),
        ed25519_public_from_secret(&HOST_ED_SEED).to_vec(),
        "dev_host_01".to_string(),
    )
    .expect("open_preview");
    assert_eq!(opened, br#"{"title":"Approve Bash"}"#);

    // Noise IK handshake + transport encrypt/decrypt
    let rev_json = serde_json::to_string(&rev_list).unwrap();
    let init_hs = uniffi_exports::tunnel_initiator_new(
        MOBILE_X_SECRET.to_vec(),
        serde_json::to_string(&host_cert).unwrap(),
        identity_pub.to_vec(),
        Some(rev_json.clone()),
        1,
        NOW + 10,
        "dev_host_01:1".to_string(),
        1,
    )
    .expect("tunnel_initiator_new");

    let resp_hs = uniffi_exports::tunnel_responder_new(
        HOST_X_SECRET.to_vec(),
        serde_json::to_string(&mobile_cert).unwrap(),
        identity_pub.to_vec(),
        Some(rev_json),
        1,
        NOW + 10,
        "dev_host_01:1".to_string(),
        1,
    )
    .expect("tunnel_responder_new");

    let msg1 = init_hs.write_message(vec![]).expect("msg1");
    let _ = resp_hs.read_message(msg1).expect("resp read msg1");
    let msg2 = resp_hs.write_message(vec![]).expect("msg2");
    let _ = init_hs.read_message(msg2).expect("init read msg2");
    assert!(init_hs.is_handshake_finished());
    assert!(resp_hs.is_handshake_finished());

    let init_sess = init_hs.into_transport().expect("init into_transport");
    let resp_sess = resp_hs.into_transport().expect("resp into_transport");
    // Double into_transport fails closed
    assert!(init_hs.into_transport().is_err());

    assert_eq!(init_sess.handshake_hash(), resp_sess.handshake_hash());
    assert_eq!(init_sess.handshake_hash().len(), 32);

    let ct = uniffi_exports::tunnel_encrypt(init_sess.clone(), b"ping".to_vec()).expect("encrypt");
    let pt = uniffi_exports::tunnel_decrypt(resp_sess.clone(), ct).expect("decrypt");
    assert_eq!(pt, b"ping");
}
