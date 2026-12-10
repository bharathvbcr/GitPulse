//! C ABI (`ffi_c`) round-trip, memory-safety, and error-handling tests for `waylode-protocol`.

use p256::ecdsa::SigningKey as P256SigningKey;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::ptr;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_approval_decision_software, sign_steering_confirm_software, verify_relay_request,
    x25519_public_from_secret,
};
use waylode_protocol::ffi_c::{
    waylode_build_approval_signing_bytes, waylode_build_steering_signing_bytes,
    waylode_byte_buf_free, waylode_derive_ed25519_public, waylode_derive_x25519_public,
    waylode_hash_canonical, waylode_hash_steering_text, waylode_open_preview,
    waylode_relay_auth_headers_free, waylode_render_canonical_tool_input, waylode_seal_preview,
    waylode_sign_relay_request, waylode_string_free, waylode_tunnel_decrypt,
    waylode_tunnel_encrypt, waylode_tunnel_free, waylode_tunnel_handshake_complete,
    waylode_tunnel_handshake_free, waylode_tunnel_initiator_new, waylode_tunnel_responder_accept,
    waylode_verify_approval_decision, waylode_verify_steering_confirm, WaylodeByteBuf,
    WaylodeNoiseHandshake, WaylodeRelayAuthHeaders, WaylodeStatus, WaylodeTunnelSession,
};
use waylode_protocol::wire::{ApprovalDecisionKind, DeviceKind};

const NOW: i64 = 1_800_000_000;
const IDENTITY_SEED: [u8; 32] = [0x11; 32];
const HOST_ED_SEED: [u8; 32] = [0x22; 32];
const HOST_X_SECRET: [u8; 32] = [0x33; 32];
const MOBILE_ED_SEED: [u8; 32] = [0x44; 32];
const MOBILE_X_SECRET: [u8; 32] = [0x55; 32];
const MOBILE_P256_SECRET: [u8; 32] = [0x66; 32];

fn cstr(s: &str) -> CString {
    CString::new(s).expect("valid CString")
}

unsafe fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "expected non-null C string");
    let s = CStr::from_ptr(ptr)
        .to_str()
        .expect("valid UTF-8")
        .to_string();
    waylode_string_free(ptr);
    s
}

unsafe fn take_byte_buf(buf: WaylodeByteBuf) -> Vec<u8> {
    let out = if buf.ptr.is_null() || buf.len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(buf.ptr, buf.len).to_vec()
    };
    waylode_byte_buf_free(buf);
    out
}

fn p256_compressed_pub(secret: &[u8; 32]) -> Vec<u8> {
    let sk = P256SigningKey::from_bytes(secret.into()).expect("valid p256 scalar");
    sk.verifying_key().to_sec1_point(true).as_bytes().to_vec()
}

fn fixture_certs_and_revocations() -> ([u8; 32], String, String, String) {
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
        Some(&p256_compressed_pub(&MOBILE_P256_SECRET)),
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("mobile cert");

    let rev = issue_revocation_list(&IDENTITY_SEED, 1, NOW - 30, NOW + 86_400, vec![])
        .expect("revocation list");

    (
        identity_pub,
        serde_json::to_string(&host_cert).unwrap(),
        serde_json::to_string(&mobile_cert).unwrap(),
        serde_json::to_string(&rev).unwrap(),
    )
}

#[test]
fn ffi_c_canonical_hash_and_render_roundtrip() {
    unsafe {
        let tool = cstr("Bash");
        let input_a = cstr(r#"{"timeout":30000,"command":"git status"}"#);
        let input_b = cstr(r#"{"command":"git status","timeout":30000}"#);
        let cwd = cstr("/repo/waylode");

        let mut hex_a: *mut c_char = ptr::null_mut();
        let mut hex_b: *mut c_char = ptr::null_mut();
        let mut rendered: *mut c_char = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();

        assert_eq!(
            waylode_hash_canonical(
                tool.as_ptr(),
                input_a.as_ptr(),
                cwd.as_ptr(),
                &mut hex_a,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        assert!(err.is_null());
        assert_eq!(
            waylode_hash_canonical(
                tool.as_ptr(),
                input_b.as_ptr(),
                cwd.as_ptr(),
                &mut hex_b,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        assert!(err.is_null());

        let sa = take_c_string(hex_a);
        let sb = take_c_string(hex_b);
        assert_eq!(sa.len(), 64);
        assert_eq!(sa, sb);

        assert_eq!(
            waylode_render_canonical_tool_input(
                tool.as_ptr(),
                input_a.as_ptr(),
                cwd.as_ptr(),
                &mut rendered,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        let rendered_str = take_c_string(rendered);
        assert!(rendered_str.contains(r#""command":"git status""#));

        // Non-canonical float must fail closed with NonCanonicalNumber
        let bad_input = cstr(r#"{"amount":1.0}"#);
        let mut bad_hex: *mut c_char = ptr::null_mut();
        assert_eq!(
            waylode_hash_canonical(
                tool.as_ptr(),
                bad_input.as_ptr(),
                cwd.as_ptr(),
                &mut bad_hex,
                &mut err
            ),
            WaylodeStatus::NonCanonicalNumber
        );
        assert!(bad_hex.is_null());
        let err_msg = take_c_string(err);
        assert!(err_msg.contains("non-canonical"));
    }
}

#[test]
fn ffi_c_approval_and_steering_signing_and_verification_roundtrip() {
    let (identity_pub, _host_cert_json, mobile_cert_json, rev_json) =
        fixture_certs_and_revocations();

    unsafe {
        let host_id = cstr("dev_host_01");
        let ticket_id = cstr("tkt_123");
        let input_sha = cstr(&"a".repeat(64));
        let decision = cstr("allow_once");
        let nonce = cstr("nonce_1");
        let mut signing_buf = WaylodeByteBuf::empty();
        let mut err: *mut c_char = ptr::null_mut();

        assert_eq!(
            waylode_build_approval_signing_bytes(
                host_id.as_ptr(),
                ticket_id.as_ptr(),
                input_sha.as_ptr(),
                decision.as_ptr(),
                nonce.as_ptr(),
                NOW,
                NOW + 600,
                &mut signing_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        let signing_bytes = take_byte_buf(signing_buf);
        assert!(!signing_bytes.is_empty());

        // Sign approval decision with software P-256 test key and verify via C ABI
        let signed_decision = sign_approval_decision_software(
            &MOBILE_P256_SECRET,
            "dev_mobile_01",
            "dev_host_01",
            "tkt_123",
            &"a".repeat(64),
            ApprovalDecisionKind::AllowOnce,
            "nonce_1",
            NOW,
            NOW + 600,
        )
        .expect("signed decision");
        let decision_json = cstr(&serde_json::to_string(&signed_decision).unwrap());
        let cert_c = cstr(&mobile_cert_json);
        let rev_c = cstr(&rev_json);
        let mut out_decision: *mut c_char = ptr::null_mut();

        assert_eq!(
            waylode_verify_approval_decision(
                decision_json.as_ptr(),
                cert_c.as_ptr(),
                identity_pub.as_ptr(),
                identity_pub.len(),
                host_id.as_ptr(),
                ticket_id.as_ptr(),
                input_sha.as_ptr(),
                rev_c.as_ptr(),
                1,
                NOW + 10,
                &mut out_decision,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        assert_eq!(take_c_string(out_decision), "allow_once");

        // Steering hash, signing bytes, and verification
        let steer_text = cstr("Run cargo test before committing");
        let mut text_hash_ptr: *mut c_char = ptr::null_mut();
        assert_eq!(
            waylode_hash_steering_text(steer_text.as_ptr(), &mut text_hash_ptr, &mut err),
            WaylodeStatus::Ok
        );
        let text_hash = take_c_string(text_hash_ptr);
        assert_eq!(text_hash.len(), 64);

        let session_key = cstr("claude:repo:1");
        let request_id = cstr("req_99");
        let route = cstr("peer_inbox");
        let text_hash_c = cstr(&text_hash);
        let mut steer_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_build_steering_signing_bytes(
                host_id.as_ptr(),
                session_key.as_ptr(),
                request_id.as_ptr(),
                route.as_ptr(),
                text_hash_c.as_ptr(),
                nonce.as_ptr(),
                NOW,
                NOW + 300,
                &mut steer_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        assert!(!take_byte_buf(steer_buf).is_empty());

        let signed_steer = sign_steering_confirm_software(
            &MOBILE_P256_SECRET,
            "dev_mobile_01",
            "dev_host_01",
            "claude:repo:1",
            "req_99",
            "peer_inbox",
            "Run cargo test before committing",
            "nonce_1",
            NOW,
            NOW + 300,
        )
        .expect("signed steering");
        let signed_steer_c = cstr(&serde_json::to_string(&signed_steer).unwrap());
        assert_eq!(
            waylode_verify_steering_confirm(
                signed_steer_c.as_ptr(),
                steer_text.as_ptr(),
                cert_c.as_ptr(),
                identity_pub.as_ptr(),
                identity_pub.len(),
                host_id.as_ptr(),
                session_key.as_ptr(),
                request_id.as_ptr(),
                route.as_ptr(),
                rev_c.as_ptr(),
                1,
                NOW + 10,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        assert!(err.is_null());
    }
}

#[test]
fn ffi_c_preview_seal_open_relay_sign_and_key_derivation() {
    unsafe {
        let mut err: *mut c_char = ptr::null_mut();

        // Derive Ed25519 & X25519 public keys
        let mut ed_pub_buf = WaylodeByteBuf::empty();
        let mut x_pub_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_derive_ed25519_public(
                HOST_ED_SEED.as_ptr(),
                HOST_ED_SEED.len(),
                &mut ed_pub_buf,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        let host_ed_pub = take_byte_buf(ed_pub_buf);
        assert_eq!(host_ed_pub, ed25519_public_from_secret(&HOST_ED_SEED));

        assert_eq!(
            waylode_derive_x25519_public(
                MOBILE_X_SECRET.as_ptr(),
                MOBILE_X_SECRET.len(),
                &mut x_pub_buf,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        let mobile_x_pub = take_byte_buf(x_pub_buf);
        assert_eq!(mobile_x_pub, x25519_public_from_secret(&MOBILE_X_SECRET));

        // Seal and open preview
        let sender_id = cstr("dev_host_01");
        let plaintext =
            br#"{"ticket_id":"tkt_1","title":"Approval","subtitle":"Bash","body":"ls"}"#;
        let mut sealed_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_seal_preview(
                sender_id.as_ptr(),
                HOST_ED_SEED.as_ptr(),
                HOST_ED_SEED.len(),
                mobile_x_pub.as_ptr(),
                mobile_x_pub.len(),
                plaintext.as_ptr(),
                plaintext.len(),
                &mut sealed_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        let sealed = take_byte_buf(sealed_buf);

        let mut opened_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_open_preview(
                sealed.as_ptr(),
                sealed.len(),
                MOBILE_X_SECRET.as_ptr(),
                MOBILE_X_SECRET.len(),
                host_ed_pub.as_ptr(),
                host_ed_pub.len(),
                sender_id.as_ptr(),
                &mut opened_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        assert_eq!(take_byte_buf(opened_buf), plaintext);

        // Sign relay request and verify
        let method = cstr("POST");
        let uri = cstr("/v1/tunnel/ws");
        let body = b"hello-relay";
        let mut headers = WaylodeRelayAuthHeaders::empty();
        assert_eq!(
            waylode_sign_relay_request(
                sender_id.as_ptr(),
                HOST_ED_SEED.as_ptr(),
                HOST_ED_SEED.len(),
                method.as_ptr(),
                uri.as_ptr(),
                1_700_000_000_000,
                body.as_ptr(),
                body.len(),
                &mut headers,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        let sig_str = CStr::from_ptr(headers.signature)
            .to_str()
            .unwrap()
            .to_string();
        let dev_str = CStr::from_ptr(headers.device).to_str().unwrap().to_string();
        let ts_str = CStr::from_ptr(headers.timestamp)
            .to_str()
            .unwrap()
            .to_string();
        waylode_relay_auth_headers_free(headers);

        assert_eq!(dev_str, "dev_host_01");
        assert_eq!(ts_str, "1700000000000");
        verify_relay_request(
            &ed25519_public_from_secret(&HOST_ED_SEED),
            "POST",
            "/v1/tunnel/ws",
            1_700_000_000_000,
            body,
            &sig_str,
        )
        .expect("relay signature verified");
    }
}

#[test]
fn ffi_c_noise_ik_tunnel_roundtrip_and_handle_safety() {
    let (identity_pub, host_cert_json, mobile_cert_json, rev_json) =
        fixture_certs_and_revocations();

    unsafe {
        let host_cert_c = cstr(&host_cert_json);
        let mobile_cert_c = cstr(&mobile_cert_json);
        let rev_c = cstr(&rev_json);
        let stream_id = cstr("dev_host_01:42");
        let mut err: *mut c_char = ptr::null_mut();

        // Initiator creates handshake + msg1
        let mut init_hs: *mut WaylodeNoiseHandshake = ptr::null_mut();
        let mut msg1_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_initiator_new(
                MOBILE_X_SECRET.as_ptr(),
                MOBILE_X_SECRET.len(),
                host_cert_c.as_ptr(),
                identity_pub.as_ptr(),
                identity_pub.len(),
                rev_c.as_ptr(),
                1,
                NOW,
                stream_id.as_ptr(),
                42,
                &mut init_hs,
                &mut msg1_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        assert!(!init_hs.is_null());
        let msg1 = take_byte_buf(msg1_buf);

        // Responder accepts msg1 -> msg2 + responder session
        let mut resp_session: *mut WaylodeTunnelSession = ptr::null_mut();
        let mut msg2_buf = WaylodeByteBuf::empty();
        let mut resp_hash_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_responder_accept(
                HOST_X_SECRET.as_ptr(),
                HOST_X_SECRET.len(),
                mobile_cert_c.as_ptr(),
                identity_pub.as_ptr(),
                identity_pub.len(),
                rev_c.as_ptr(),
                1,
                NOW,
                stream_id.as_ptr(),
                42,
                msg1.as_ptr(),
                msg1.len(),
                &mut resp_session,
                &mut msg2_buf,
                &mut resp_hash_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        let msg2 = take_byte_buf(msg2_buf);
        let resp_hash = take_byte_buf(resp_hash_buf);

        // Initiator completes handshake with msg2 -> initiator session
        let mut init_session: *mut WaylodeTunnelSession = ptr::null_mut();
        let mut init_hash_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_handshake_complete(
                init_hs,
                msg2.as_ptr(),
                msg2.len(),
                &mut init_session,
                &mut init_hash_buf,
                &mut err,
            ),
            WaylodeStatus::Ok
        );
        let init_hash = take_byte_buf(init_hash_buf);
        assert_eq!(init_hash, resp_hash);

        // Double-free / use-after-consume of handshake handle must be safe and return InvalidHandle
        waylode_tunnel_handshake_free(init_hs);
        waylode_tunnel_handshake_free(init_hs);
        let mut dup_session: *mut WaylodeTunnelSession = ptr::null_mut();
        let mut dup_hash = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_handshake_complete(
                init_hs,
                msg2.as_ptr(),
                msg2.len(),
                &mut dup_session,
                &mut dup_hash,
                &mut err,
            ),
            WaylodeStatus::InvalidHandle
        );
        waylode_string_free(err);

        // Encrypt on initiator, decrypt on responder
        let payload = b"encrypted tunnel control-plane frame";
        let mut ct_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_encrypt(
                init_session,
                payload.as_ptr(),
                payload.len(),
                &mut ct_buf,
                &mut err
            ),
            WaylodeStatus::Ok
        );
        let ct = take_byte_buf(ct_buf);

        let mut pt_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_decrypt(resp_session, ct.as_ptr(), ct.len(), &mut pt_buf, &mut err),
            WaylodeStatus::Ok
        );
        assert_eq!(take_byte_buf(pt_buf), payload);

        // Replaying the same ciphertext must return ReplayDetected
        let mut replay_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_decrypt(
                resp_session,
                ct.as_ptr(),
                ct.len(),
                &mut replay_buf,
                &mut err
            ),
            WaylodeStatus::ReplayDetected
        );
        waylode_string_free(err);

        // Free sessions twice (double-free safe) and verify use-after-free returns InvalidHandle
        waylode_tunnel_free(init_session);
        waylode_tunnel_free(init_session);
        waylode_tunnel_free(resp_session);
        waylode_tunnel_free(ptr::null_mut());

        let mut uaf_buf = WaylodeByteBuf::empty();
        assert_eq!(
            waylode_tunnel_encrypt(
                init_session,
                payload.as_ptr(),
                payload.len(),
                &mut uaf_buf,
                &mut err
            ),
            WaylodeStatus::InvalidHandle
        );
        waylode_string_free(err);
    }
}

#[test]
fn ffi_c_null_pointers_invalid_utf8_and_bad_lengths_fail_safely() {
    unsafe {
        let mut out_str: *mut c_char = ptr::null_mut();
        let mut out_buf = WaylodeByteBuf::empty();
        let mut err: *mut c_char = ptr::null_mut();

        // Null pointer checks
        assert_eq!(
            waylode_hash_canonical(
                ptr::null(),
                ptr::null(),
                ptr::null(),
                &mut out_str,
                &mut err
            ),
            WaylodeStatus::NullPointer
        );
        waylode_string_free(err);

        assert_eq!(
            waylode_hash_canonical(
                cstr("Bash").as_ptr(),
                cstr("{}").as_ptr(),
                cstr("/").as_ptr(),
                ptr::null_mut(),
                &mut err
            ),
            WaylodeStatus::NullPointer
        );
        waylode_string_free(err);

        // Invalid UTF-8 C string
        let bad_utf8: [u8; 3] = [0xff, 0xfe, 0x00];
        assert_eq!(
            waylode_hash_steering_text(bad_utf8.as_ptr() as *const c_char, &mut out_str, &mut err),
            WaylodeStatus::InvalidUtf8
        );
        waylode_string_free(err);

        // Bad key length
        let short_key = [0x01u8; 16];
        assert_eq!(
            waylode_derive_ed25519_public(
                short_key.as_ptr(),
                short_key.len(),
                &mut out_buf,
                &mut err
            ),
            WaylodeStatus::InvalidInput
        );
        waylode_string_free(err);

        // Null key pointer with non-zero length
        assert_eq!(
            waylode_derive_x25519_public(ptr::null(), 32, &mut out_buf, &mut err),
            WaylodeStatus::NullPointer
        );
        waylode_string_free(err);

        // Freeing null / empty buffers is always safe
        waylode_string_free(ptr::null_mut());
        waylode_byte_buf_free(WaylodeByteBuf::empty());
        waylode_relay_auth_headers_free(WaylodeRelayAuthHeaders::empty());
    }
}
