//! Automated host FFI round-trip test invoking generated UniFFI bindings against the
//! compiled `libwaylode_protocol` `cdylib`.
//!
//! Run with:
//! `cargo test --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml --features uniffi-cli --test uniffi_host_roundtrip`

#![cfg(feature = "uniffi-cli")]
// Integration test spawns `cargo`, `uniffi-bindgen`, and `python3` in an isolated test binary
// outside the desktop `src-tauri` process (where `LockedSpawn` lives).
#![allow(clippy::disallowed_methods)]

use p256::ecdsa::SigningKey as P256SigningKey;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_protocol::canonical::{hex_encode, input_sha256_hex};
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_approval_decision_software, sign_steering_confirm_software, x25519_public_from_secret,
};
use waylode_protocol::wire::{ApprovalDecisionKind, DeviceKind};

const NOW: i64 = 1_800_000_000;
const IDENTITY_SEED: [u8; 32] = [0x11; 32];
const HOST_ED_SEED: [u8; 32] = [0x22; 32];
const HOST_X_SECRET: [u8; 32] = [0x33; 32];
const MOBILE_ED_SEED: [u8; 32] = [0x44; 32];
const MOBILE_X_SECRET: [u8; 32] = [0x55; 32];
const MOBILE_P256_SECRET: [u8; 32] = [0x66; 32];

fn cdylib_filename() -> &'static str {
    if cfg!(target_os = "macos") {
        "libwaylode_protocol.dylib"
    } else if cfg!(target_os = "windows") {
        "waylode_protocol.dll"
    } else {
        "libwaylode_protocol.so"
    }
}

fn p256_compressed_pub(secret: &[u8; 32]) -> Vec<u8> {
    let sk = P256SigningKey::from_bytes(secret.into()).expect("valid p256 test scalar");
    sk.verifying_key().to_sec1_point(true).as_bytes().to_vec()
}

fn find_target_dir(manifest_dir: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("target"))
}

#[test]
fn host_uniffi_generated_bindings_full_roundtrip() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest_path = manifest_dir.join("Cargo.toml");
    let target_dir = find_target_dir(&manifest_dir);
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());

    // 1. Ensure the UniFFI cdylib is built.
    let build_lib = Command::new(&cargo)
        .current_dir(&manifest_dir)
        .args([
            "build",
            "--manifest-path",
            manifest_path.to_str().unwrap(),
            "--lib",
            "--features",
            "uniffi",
            "--locked",
        ])
        .status()
        .expect("spawn cargo build --lib");
    assert!(
        build_lib.success(),
        "cargo build --lib --features uniffi failed"
    );

    let cdylib_path = target_dir.join("debug").join(cdylib_filename());
    assert!(
        cdylib_path.exists(),
        "expected compiled cdylib at {}",
        cdylib_path.display()
    );

    // 2. Ensure the pinned workspace uniffi-bindgen CLI is built.
    let build_bindgen = Command::new(&cargo)
        .current_dir(&manifest_dir)
        .args([
            "build",
            "--manifest-path",
            manifest_path.to_str().unwrap(),
            "--features",
            "uniffi-cli",
            "--bin",
            "uniffi-bindgen",
            "--locked",
        ])
        .status()
        .expect("spawn cargo build uniffi-bindgen");
    assert!(build_bindgen.success(), "cargo build uniffi-bindgen failed");

    let bindgen_bin = target_dir.join("debug").join(if cfg!(windows) {
        "uniffi-bindgen.exe"
    } else {
        "uniffi-bindgen"
    });
    assert!(bindgen_bin.exists(), "missing {}", bindgen_bin.display());

    // 3. Generate Python bindings directly from the compiled cdylib metadata.
    let tmp_dir = target_dir.join("uniffi-host-roundtrip-test");
    if tmp_dir.exists() {
        fs::remove_dir_all(&tmp_dir).expect("clean temp dir");
    }
    fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let gen_status = Command::new(&bindgen_bin)
        .current_dir(&manifest_dir)
        .args([
            "generate",
            "--library",
            cdylib_path.to_str().unwrap(),
            "--language",
            "python",
            "--no-format",
            "--out-dir",
            tmp_dir.to_str().unwrap(),
        ])
        .status()
        .expect("run uniffi-bindgen generate --language python");
    assert!(
        gen_status.success(),
        "uniffi-bindgen python generation failed"
    );

    // Copy cdylib next to generated waylode_protocol.py so ctypes loads the exact build.
    fs::copy(&cdylib_path, tmp_dir.join(cdylib_filename())).expect("copy cdylib");

    // 4. Produce deterministic signed fixtures matching the KAT vectors.
    let identity_pub = ed25519_public_from_secret(&IDENTITY_SEED);
    let host_ed_pub = ed25519_public_from_secret(&HOST_ED_SEED);
    let host_x_pub = x25519_public_from_secret(&HOST_X_SECRET);
    let mobile_ed_pub = ed25519_public_from_secret(&MOBILE_ED_SEED);
    let mobile_x_pub = x25519_public_from_secret(&MOBILE_X_SECRET);

    let host_cert = issue_device_certificate(
        &IDENTITY_SEED,
        "dev_host_01",
        DeviceKind::Desktop,
        "MacBook Pro",
        &host_ed_pub,
        &host_x_pub,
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
        &mobile_ed_pub,
        &mobile_x_pub,
        Some(&p256_compressed_pub(&MOBILE_P256_SECRET)),
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("mobile cert");

    let rev_list = issue_revocation_list(
        &IDENTITY_SEED,
        3,
        NOW - 30,
        NOW + 86_400,
        vec!["dev_lost_01".into()],
    )
    .expect("revocation list");

    let tool_input = json!({ "cmd": "ls -la" });
    let expected_input_sha256 = input_sha256_hex("Bash", &tool_input, "/repo").expect("sha256");

    let signed_decision = sign_approval_decision_software(
        &MOBILE_P256_SECRET,
        "dev_mobile_01",
        "dev_host_01",
        "tkt_1001",
        &expected_input_sha256,
        ApprovalDecisionKind::AllowOnce,
        "nonce_kat_01",
        NOW,
        NOW + 120,
    )
    .expect("signed decision");

    let steering_text = "Run cargo test --workspace";
    let signed_steering = sign_steering_confirm_software(
        &MOBILE_P256_SECRET,
        "dev_mobile_01",
        "dev_host_01",
        "claude:repo:1",
        "req_1",
        "peer_inbox",
        steering_text,
        "nonce_steer_01",
        NOW,
        NOW + 300,
    )
    .expect("signed steering");

    let relay_vec: Value =
        serde_json::from_str(include_str!("vectors/relay_request_signing_v1.json")).unwrap();
    let approval_vec: Value =
        serde_json::from_str(include_str!("vectors/approval_canonical_v1.json")).unwrap();

    let fixtures = json!({
        "now_sec": NOW,
        "identity_pub_hex": hex_encode(&identity_pub),
        "host_ed_seed_hex": hex_encode(&HOST_ED_SEED),
        "host_ed_pub_hex": hex_encode(&host_ed_pub),
        "host_x_secret_hex": hex_encode(&HOST_X_SECRET),
        "host_x_pub_hex": hex_encode(&host_x_pub),
        "mobile_ed_seed_hex": hex_encode(&MOBILE_ED_SEED),
        "mobile_ed_pub_hex": hex_encode(&mobile_ed_pub),
        "mobile_x_secret_hex": hex_encode(&MOBILE_X_SECRET),
        "mobile_x_pub_hex": hex_encode(&mobile_x_pub),
        "host_cert_json": serde_json::to_string(&host_cert).unwrap(),
        "mobile_cert_json": serde_json::to_string(&mobile_cert).unwrap(),
        "revocations_json": serde_json::to_string(&rev_list).unwrap(),
        "signed_decision_json": serde_json::to_string(&signed_decision).unwrap(),
        "signed_steering_json": serde_json::to_string(&signed_steering).unwrap(),
        "steering_text": steering_text,
        "expected_canonical_tool_input": approval_vec["canonical_tool_input_utf8"],
        "expected_input_sha256": expected_input_sha256,
        "expected_approval_preimage_hex": approval_vec["approval_signing_preimage_hex"],
        "relay_vec": relay_vec,
    });
    let fixtures_path = tmp_dir.join("fixtures.json");
    fs::write(
        &fixtures_path,
        serde_json::to_vec_pretty(&fixtures).unwrap(),
    )
    .expect("write fixtures.json");

    // 5. Execute the Python FFI round-trip script against the generated UniFFI bindings.
    let py_script = r#"
import json
import sys
from pathlib import Path

sys.path.insert(0, sys.argv[1])
fixtures = json.loads(Path(sys.argv[2]).read_text())

import waylode_protocol as wp

# 1. hash_canonical & render_canonical_tool_input
rendered = wp.render_canonical_tool_input("Bash", '{"cmd":"ls -la"}', "/repo")
assert rendered == fixtures["expected_canonical_tool_input"], f"rendered mismatch: {rendered}"

digest = wp.hash_canonical("Bash", '{"cmd":"ls -la"}', "/repo")
assert digest == fixtures["expected_input_sha256"], f"digest mismatch: {digest}"

# Non-canonical number fails closed with ProtocolError.NonCanonicalNumber
try:
    wp.hash_canonical("Bash", '{"n": 1.0}', "/repo")
    raise AssertionError("expected NonCanonicalNumber")
except wp.ProtocolError.NonCanonicalNumber:
    pass

# 2. build_approval_signing_bytes & verify_approval_decision
signing_bytes = wp.build_approval_signing_bytes(
    "dev_host_01",
    "tkt_1001",
    digest,
    wp.ApprovalDecisionKind.ALLOW_ONCE,
    "nonce_kat_01",
    fixtures["now_sec"],
    fixtures["now_sec"] + 120,
)
assert signing_bytes.hex() == fixtures["expected_approval_preimage_hex"]

identity_pub = bytes.fromhex(fixtures["identity_pub_hex"])
verified_kind = wp.verify_approval_decision(
    fixtures["signed_decision_json"],
    fixtures["mobile_cert_json"],
    identity_pub,
    "dev_host_01",
    "tkt_1001",
    digest,
    fixtures["revocations_json"],
    3,
    fixtures["now_sec"] + 5,
)
assert verified_kind == wp.ApprovalDecisionKind.ALLOW_ONCE

# Tampered ticket binding must fail closed
try:
    wp.verify_approval_decision(
        fixtures["signed_decision_json"],
        fixtures["mobile_cert_json"],
        identity_pub,
        "dev_host_01",
        "tkt_wrong",
        digest,
        fixtures["revocations_json"],
        3,
        fixtures["now_sec"] + 5,
    )
    raise AssertionError("expected BindingMismatch")
except wp.ProtocolError.BindingMismatch:
    pass

# 3. Steering hash, signing bytes, and verification
text_sha = wp.hash_steering_text(fixtures["steering_text"])
assert len(text_sha) == 64
steer_bytes = wp.build_steering_signing_bytes(
    "dev_host_01",
    "claude:repo:1",
    "req_1",
    "peer_inbox",
    text_sha,
    "nonce_steer_01",
    fixtures["now_sec"],
    fixtures["now_sec"] + 300,
)
assert steer_bytes.startswith(b"gitpulse-steering/v1\n")
wp.verify_steering_confirm(
    fixtures["signed_steering_json"],
    fixtures["steering_text"],
    fixtures["mobile_cert_json"],
    identity_pub,
    "dev_host_01",
    "claude:repo:1",
    "req_1",
    "peer_inbox",
    fixtures["revocations_json"],
    3,
    fixtures["now_sec"] + 5,
)

# 4. derive_ed25519_public & derive_x25519_public
assert wp.derive_ed25519_public(bytes.fromhex(fixtures["mobile_ed_seed_hex"])).hex() == fixtures["mobile_ed_pub_hex"]
assert wp.derive_x25519_public(bytes.fromhex(fixtures["mobile_x_secret_hex"])).hex() == fixtures["mobile_x_pub_hex"]

# 5. sign_relay_request
rv = fixtures["relay_vec"]
headers = wp.sign_relay_request(
    rv["device_id"],
    bytes.fromhex(rv["ed25519_seed_hex"]),
    rv["method"],
    rv["request_uri"],
    rv["timestamp_ms"],
    rv["body_utf8"].encode("utf-8"),
)
assert headers.device_id == rv["device_id"]
assert headers.timestamp_ms == rv["timestamp_ms"]
assert headers.signature_b64 == rv["signature_b64"]

# 6. seal_preview & open_preview
preview_pt = json.dumps({
    "ticket_id": "tkt_1001",
    "title": "Bash approval",
    "subtitle": "GitPulse",
    "body": "ls -la",
}).encode("utf-8")
sealed = wp.seal_preview(
    "dev_host_01",
    bytes.fromhex(fixtures["host_ed_seed_hex"]),
    bytes.fromhex(fixtures["mobile_x_pub_hex"]),
    preview_pt,
)
assert len(sealed) <= 2048
opened = wp.open_preview(
    sealed,
    bytes.fromhex(fixtures["mobile_x_secret_hex"]),
    bytes.fromhex(fixtures["host_ed_pub_hex"]),
    "dev_host_01",
)
assert opened == preview_pt

try:
    wp.open_preview(
        sealed,
        bytes.fromhex(fixtures["mobile_x_secret_hex"]),
        bytes.fromhex(fixtures["host_ed_pub_hex"]),
        "wrong_host",
    )
    raise AssertionError("expected BindingMismatch on wrong sender")
except wp.ProtocolError.BindingMismatch:
    pass

# 7. Full Noise IK handshake + tunnel_encrypt / tunnel_decrypt + replay rejection
init_hs = wp.tunnel_initiator_new(
    bytes.fromhex(fixtures["mobile_x_secret_hex"]),
    fixtures["host_cert_json"],
    identity_pub,
    fixtures["revocations_json"],
    3,
    fixtures["now_sec"] + 5,
    "dev_host_01:9",
    9,
)
resp_hs = wp.tunnel_responder_new(
    bytes.fromhex(fixtures["host_x_secret_hex"]),
    fixtures["mobile_cert_json"],
    identity_pub,
    fixtures["revocations_json"],
    3,
    fixtures["now_sec"] + 5,
    "dev_host_01:9",
    9,
)
assert not init_hs.is_handshake_finished()
msg1 = init_hs.write_message(b"")
assert resp_hs.read_message(msg1) == b""
msg2 = resp_hs.write_message(b"")
assert init_hs.read_message(msg2) == b""
assert init_hs.is_handshake_finished()
assert resp_hs.is_handshake_finished()

client_sess = init_hs.into_transport()
host_sess = resp_hs.into_transport()
assert client_sess.handshake_hash() == host_sess.handshake_hash()
assert len(client_sess.handshake_hash()) == 32
assert client_sess.stream_id() == "dev_host_01:9"
assert client_sess.host_epoch() == 9
assert client_sess.is_initiator() is True
assert host_sess.is_initiator() is False

ct_c2h = wp.tunnel_encrypt(client_sess, b'{"type":"ping","ts_ms":1}')
assert wp.tunnel_decrypt(host_sess, ct_c2h) == b'{"type":"ping","ts_ms":1}'

ct_h2c = wp.tunnel_encrypt(host_sess, b'{"type":"pong","ts_ms":1}')
assert wp.tunnel_decrypt(client_sess, ct_h2c) == b'{"type":"pong","ts_ms":1}'

# Replay must fail closed with ProtocolError.ReplayDetected
try:
    wp.tunnel_decrypt(host_sess, ct_c2h)
    raise AssertionError("expected ReplayDetected")
except wp.ProtocolError.ReplayDetected:
    pass

print("ALL UNIFFI HOST FFI ROUND-TRIP CHECKS PASSED")
"#;

    let script_path = tmp_dir.join("roundtrip.py");
    fs::write(&script_path, py_script).expect("write roundtrip.py");

    let output = Command::new("python3")
        .arg(&script_path)
        .arg(&tmp_dir)
        .arg(&fixtures_path)
        .output()
        .expect("run python3 host FFI roundtrip test");

    if !output.status.success() {
        panic!(
            "Host UniFFI Python roundtrip test failed!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let _ = fs::remove_dir_all(&tmp_dir);
}
