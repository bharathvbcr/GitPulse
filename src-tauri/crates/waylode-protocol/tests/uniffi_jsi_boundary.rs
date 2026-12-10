//! UniFFI & JSI boundary tests for `waylode-protocol`.
//!
//! Verifies:
//! 1. `derive_ed25519_public` and `derive_x25519_public` match core crypto and fail closed on bad lengths.
//! 2. Native `tunnel_initiator_new` -> `tunnel_handshake_complete` registers an opaque `session_id`
//!    in the shared handle registry that JSI `tunnel_encrypt` / `tunnel_decrypt` / `tunnel_close`
//!    operate on without raw key material ever crossing into JS.
//! 3. JSI-safe canonicalization/hashing exports match the Rust KAT functions byte-for-byte.

use waylode_protocol::crypto::{ed25519_public_from_secret, x25519_public_from_secret};
#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
use waylode_protocol::crypto::{issue_device_certificate, issue_revocation_list};
use waylode_protocol::uniffi_api;
#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
use waylode_protocol::wire::DeviceKind;

#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
const NOW: i64 = 1_800_000_000;
#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
const IDENTITY_SEED: [u8; 32] = [0x11; 32];
const HOST_ED_SEED: [u8; 32] = [0x22; 32];
const HOST_X_SECRET: [u8; 32] = [0x33; 32];
#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
const MOBILE_ED_SEED: [u8; 32] = [0x44; 32];
#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
const MOBILE_X_SECRET: [u8; 32] = [0x55; 32];

#[test]
fn derive_public_keys_match_core_crypto_and_reject_invalid_lengths() {
    let ed_pub = uniffi_api::derive_ed25519_public(&HOST_ED_SEED).expect("ed25519 pub");
    assert_eq!(ed_pub, ed25519_public_from_secret(&HOST_ED_SEED).to_vec());

    let x_pub = uniffi_api::derive_x25519_public(&HOST_X_SECRET).expect("x25519 pub");
    assert_eq!(x_pub, x25519_public_from_secret(&HOST_X_SECRET).to_vec());

    assert!(uniffi_api::derive_ed25519_public(&[0u8; 31]).is_err());
    assert!(uniffi_api::derive_x25519_public(&[0u8; 33]).is_err());

    #[cfg(feature = "native-ffi")]
    {
        assert_eq!(
            uniffi_api::native::derive_ed25519_public(HOST_ED_SEED.to_vec()).unwrap(),
            ed_pub
        );
        assert_eq!(
            uniffi_api::native::derive_x25519_public(HOST_X_SECRET.to_vec()).unwrap(),
            x_pub
        );
    }
}

#[cfg(all(feature = "jsi-ffi", feature = "native-ffi"))]
#[test]
fn native_handshake_shares_opaque_handle_with_jsi_encrypt_decrypt_and_close() {
    let identity_pub = ed25519_public_from_secret(&IDENTITY_SEED);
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
        None,
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("mobile cert");
    let rev_list = issue_revocation_list(&IDENTITY_SEED, 1, NOW - 60, NOW + 86_400, vec![])
        .expect("revocation list");

    let host_cert_json = serde_json::to_string(&host_cert).unwrap();
    let mobile_cert_json = serde_json::to_string(&mobile_cert).unwrap();
    let rev_json = serde_json::to_string(&rev_list).unwrap();

    // 1. Native layer starts initiator handshake with Keychain X25519 secret.
    let init = uniffi_api::native::tunnel_initiator_new(
        MOBILE_X_SECRET.to_vec(),
        host_cert_json,
        identity_pub.to_vec(),
        Some(rev_json.clone()),
        1,
        NOW,
        "dev_host_01:7".to_string(),
        7,
    )
    .expect("initiator new");
    assert!(init.session_id.starts_with("wl-tun-"));
    assert!(!init.handshake_init.is_empty());

    // 2. Host responder accepts msg1 and returns msg2.
    let resp = uniffi_api::native::tunnel_responder_accept(
        HOST_X_SECRET.to_vec(),
        mobile_cert_json,
        identity_pub.to_vec(),
        Some(rev_json),
        1,
        NOW,
        "dev_host_01:7".to_string(),
        7,
        init.handshake_init,
    )
    .expect("responder accept");

    // 3. Native layer completes handshake, promoting opaque handle into TUNNEL_REGISTRY.
    let handshake_hash =
        uniffi_api::native::tunnel_handshake_complete(init.session_id.clone(), resp.handshake_init)
            .expect("handshake complete");
    assert_eq!(handshake_hash.len(), 32);

    // 4. JSI layer encrypts & decrypts using ONLY the opaque session_id handle.
    let msg = b"live encrypted PTY output frame".to_vec();
    let ct =
        uniffi_api::jsi::tunnel_encrypt(init.session_id.clone(), msg.clone()).expect("jsi encrypt");
    let pt =
        uniffi_api::jsi::tunnel_decrypt(resp.session_id.clone(), ct.clone()).expect("jsi decrypt");
    assert_eq!(pt, msg);

    // Replay of the same ciphertext fails closed on the sliding replay window.
    assert!(uniffi_api::jsi::tunnel_decrypt(resp.session_id.clone(), ct).is_err());

    // 5. Closing via JSI removes the handle and rejects subsequent calls.
    uniffi_api::jsi::tunnel_close(init.session_id.clone());
    uniffi_api::jsi::tunnel_close(resp.session_id.clone());
    assert!(uniffi_api::jsi::tunnel_encrypt(init.session_id, b"after close".to_vec()).is_err());
}

#[cfg(feature = "jsi-ffi")]
#[test]
fn jsi_stateless_canonical_and_hash_exports_match_rust_core() {
    let tool = "Bash".to_string();
    let input = r#"{"b":2,"a":1}"#.to_string();
    let cwd = "/repo".to_string();

    let jsi_hash = uniffi_api::jsi::hash_canonical(tool.clone(), input.clone(), cwd.clone())
        .expect("jsi hash_canonical");
    let core_hash = uniffi_api::hash_canonical(&tool, &input, &cwd).expect("core hash_canonical");
    assert_eq!(jsi_hash, core_hash);

    let jsi_rendered =
        uniffi_api::jsi::render_canonical_tool_input(tool.clone(), input.clone(), cwd.clone())
            .expect("jsi render");
    let core_rendered =
        uniffi_api::render_canonical_tool_input(&tool, &input, &cwd).expect("core render");
    assert_eq!(jsi_rendered, core_rendered);

    assert_eq!(
        uniffi_api::jsi::hash_steering_text("hello steering".to_string()),
        uniffi_api::hash_steering_text("hello steering")
    );
}
