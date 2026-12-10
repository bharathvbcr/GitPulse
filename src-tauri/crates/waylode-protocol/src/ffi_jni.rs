//! Direct Android JNI exports matching `com.gitpulse.crypto.WaylodeRustBridge` (16 methods).
//!
//! Security & memory-safety invariants:
//! - Every JNI entry point catches Rust panics with [`std::panic::catch_unwind`] and throws a
//!   Java exception rather than unwinding across FFI.
//! - Every JNI object/string/byte-array input is checked for null before dereferencing.
//! - Sensitive key material copied out of JVM byte arrays is wrapped in [`zeroize::Zeroizing`]
//!   so it is zeroed immediately on drop.
//! - Opaque `Long` handles for `NoiseHandshake` and `TunnelSession` are backed by
//!   [`crate::handles`], making double-free and use-after-free impossible.

use crate::error::ProtocolError;
use crate::handles;
use crate::uniffi_api;
use crate::wire::ApprovalDecisionKind;
use jni::objects::{JByteArray, JClass, JString, JValue};
use jni::sys::{jbyteArray, jlong, jobject, jstring};
use jni::JNIEnv;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use zeroize::Zeroizing;

fn throw_java_exception(env: &mut JNIEnv<'_>, class: &str, message: &str) {
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new(class, message);
    }
}

fn jni_guard_ptr<T>(
    env: &mut JNIEnv<'_>,
    f: impl FnOnce(&mut JNIEnv<'_>) -> Result<*mut T, String>,
) -> *mut T {
    match catch_unwind(AssertUnwindSafe(|| f(env))) {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(msg)) => {
            throw_java_exception(env, "java/lang/IllegalStateException", &msg);
            ptr::null_mut()
        }
        Err(_) => {
            throw_java_exception(
                env,
                "java/lang/RuntimeException",
                "unexpected Rust panic caught across JNI boundary",
            );
            ptr::null_mut()
        }
    }
}

fn jni_guard_unit(env: &mut JNIEnv<'_>, f: impl FnOnce(&mut JNIEnv<'_>) -> Result<(), String>) {
    match catch_unwind(AssertUnwindSafe(|| f(env))) {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => {
            throw_java_exception(env, "java/lang/IllegalStateException", &msg);
        }
        Err(_) => {
            throw_java_exception(
                env,
                "java/lang/RuntimeException",
                "unexpected Rust panic caught across JNI boundary",
            );
        }
    }
}

fn get_string(env: &mut JNIEnv<'_>, s: &JString<'_>, name: &str) -> Result<String, String> {
    if s.is_null() {
        return Err(format!("{name} must not be null"));
    }
    env.get_string(s)
        .map(String::from)
        .map_err(|e| format!("failed to read JNI string {name}: {e}"))
}

fn get_optional_string(
    env: &mut JNIEnv<'_>,
    s: &JString<'_>,
    name: &str,
) -> Result<Option<String>, String> {
    if s.is_null() {
        return Ok(None);
    }
    let val: String = env
        .get_string(s)
        .map(String::from)
        .map_err(|e| format!("failed to read JNI string {name}: {e}"))?;
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

fn get_bytes(env: &JNIEnv<'_>, arr: &JByteArray<'_>, name: &str) -> Result<Vec<u8>, String> {
    if arr.is_null() {
        return Err(format!("{name} must not be null"));
    }
    env.convert_byte_array(arr)
        .map_err(|e| format!("failed to read JNI byte[] {name}: {e}"))
}

fn get_secret_bytes(
    env: &JNIEnv<'_>,
    arr: &JByteArray<'_>,
    name: &str,
) -> Result<Zeroizing<Vec<u8>>, String> {
    Ok(Zeroizing::new(get_bytes(env, arr, name)?))
}

fn parse_decision_kind(decision: &str) -> Result<ApprovalDecisionKind, String> {
    match decision {
        "allow_once" => Ok(ApprovalDecisionKind::AllowOnce),
        "deny" => Ok(ApprovalDecisionKind::Deny),
        "deny_and_interrupt" => Ok(ApprovalDecisionKind::DenyAndInterrupt),
        _ => Err(format!("invalid approval decision: {decision}")),
    }
}

fn make_kotlin_pair(env: &mut JNIEnv<'_>, handle: u64, bytes: &[u8]) -> Result<jobject, String> {
    let boxed_handle = env
        .call_static_method(
            "java/lang/Long",
            "valueOf",
            "(J)Ljava/lang/Long;",
            &[JValue::Long(handle as jlong)],
        )
        .map_err(|e| format!("Long.valueOf failed: {e}"))?
        .l()
        .map_err(|e| format!("Long.valueOf object extraction failed: {e}"))?;
    let jbytes = env
        .byte_array_from_slice(bytes)
        .map_err(|e| format!("byte_array_from_slice failed: {e}"))?;
    let pair = env
        .new_object(
            "kotlin/Pair",
            "(Ljava/lang/Object;Ljava/lang/Object;)V",
            &[JValue::Object(&boxed_handle), JValue::Object(&jbytes)],
        )
        .map_err(|e| format!("kotlin.Pair construction failed: {e}"))?;
    Ok(pair.into_raw())
}

fn err_str(e: ProtocolError) -> String {
    e.to_string()
}

/// JNI export for `WaylodeRustBridge.nativeHashCanonical`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeHashCanonical<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    tool_name: JString<'local>,
    tool_input_json: JString<'local>,
    cwd: JString<'local>,
) -> jstring {
    jni_guard_ptr(&mut env, |env| {
        let tool_name = get_string(env, &tool_name, "toolName")?;
        let tool_input_json = get_string(env, &tool_input_json, "toolInputJson")?;
        let cwd = get_string(env, &cwd, "cwd")?;
        let hex =
            uniffi_api::hash_canonical(&tool_name, &tool_input_json, &cwd).map_err(err_str)?;
        env.new_string(hex)
            .map(JString::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeRenderCanonicalToolInput`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeRenderCanonicalToolInput<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    tool_name: JString<'local>,
    tool_input_json: JString<'local>,
    cwd: JString<'local>,
) -> jstring {
    jni_guard_ptr(&mut env, |env| {
        let tool_name = get_string(env, &tool_name, "toolName")?;
        let tool_input_json = get_string(env, &tool_input_json, "toolInputJson")?;
        let cwd = get_string(env, &cwd, "cwd")?;
        let rendered = uniffi_api::render_canonical_tool_input(&tool_name, &tool_input_json, &cwd)
            .map_err(err_str)?;
        env.new_string(rendered)
            .map(JString::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeBuildApprovalSigningBytes`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeBuildApprovalSigningBytes<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    host_id: JString<'local>,
    ticket_id: JString<'local>,
    input_sha256: JString<'local>,
    decision: JString<'local>,
    nonce: JString<'local>,
    issued_at: jlong,
    expires_at: jlong,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let host_id = get_string(env, &host_id, "hostId")?;
        let ticket_id = get_string(env, &ticket_id, "ticketId")?;
        let input_sha256 = get_string(env, &input_sha256, "inputSha256")?;
        let decision = parse_decision_kind(&get_string(env, &decision, "decision")?)?;
        let nonce = get_string(env, &nonce, "nonce")?;
        let bytes = uniffi_api::build_approval_signing_bytes(
            &host_id,
            &ticket_id,
            &input_sha256,
            decision,
            &nonce,
            issued_at,
            expires_at,
        )
        .map_err(err_str)?;
        env.byte_array_from_slice(&bytes)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeHashSteeringText`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeHashSteeringText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
) -> jstring {
    jni_guard_ptr(&mut env, |env| {
        let text = get_string(env, &text, "text")?;
        let hex = uniffi_api::hash_steering_text(&text);
        env.new_string(hex)
            .map(JString::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeBuildSteeringSigningBytes`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeBuildSteeringSigningBytes<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    host_id: JString<'local>,
    session_key: JString<'local>,
    request_id: JString<'local>,
    expect_route: JString<'local>,
    text_sha256: JString<'local>,
    nonce: JString<'local>,
    issued_at: jlong,
    expires_at: jlong,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let host_id = get_string(env, &host_id, "hostId")?;
        let session_key = get_string(env, &session_key, "sessionKey")?;
        let request_id = get_string(env, &request_id, "requestId")?;
        let expect_route = get_string(env, &expect_route, "expectRoute")?;
        let text_sha256 = get_string(env, &text_sha256, "textSha256")?;
        let nonce = get_string(env, &nonce, "nonce")?;
        let bytes = uniffi_api::build_steering_signing_bytes(
            &host_id,
            &session_key,
            &request_id,
            &expect_route,
            &text_sha256,
            &nonce,
            issued_at,
            expires_at,
        )
        .map_err(err_str)?;
        env.byte_array_from_slice(&bytes)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeVerifyApprovalDecision`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeVerifyApprovalDecision<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    decision_json: JString<'local>,
    cert_json: JString<'local>,
    identity_pub_ed25519: JByteArray<'local>,
    expected_host_id: JString<'local>,
    expected_ticket_id: JString<'local>,
    expected_input_sha256: JString<'local>,
    revocations_json: JString<'local>,
    min_revocation_version: jlong,
    now_sec: jlong,
) -> jstring {
    jni_guard_ptr(&mut env, |env| {
        let decision_json = get_string(env, &decision_json, "decisionJson")?;
        let cert_json = get_string(env, &cert_json, "certJson")?;
        let identity_pub = get_bytes(env, &identity_pub_ed25519, "identityPubEd25519")?;
        let expected_host_id = get_string(env, &expected_host_id, "expectedHostId")?;
        let expected_ticket_id = get_string(env, &expected_ticket_id, "expectedTicketId")?;
        let expected_input_sha256 = get_string(env, &expected_input_sha256, "expectedInputSha256")?;
        let revocations_json = get_string(env, &revocations_json, "revocationsJson")?;
        let min_rev = u64::try_from(min_revocation_version)
            .map_err(|_| "minRevocationVersion must be non-negative".to_string())?;
        let kind = uniffi_api::verify_approval_decision(
            &decision_json,
            &cert_json,
            &identity_pub,
            &expected_host_id,
            &expected_ticket_id,
            &expected_input_sha256,
            &revocations_json,
            min_rev,
            now_sec,
        )
        .map_err(err_str)?;
        env.new_string(kind.as_wire_str())
            .map(JString::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeOpenPreview`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeOpenPreview<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    sealed_bytes: JByteArray<'local>,
    recipient_x25519_secret: JByteArray<'local>,
    sender_ed25519_pub: JByteArray<'local>,
    expected_sender_device_id: JString<'local>,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let sealed = get_bytes(env, &sealed_bytes, "sealedBytes")?;
        let secret = get_secret_bytes(env, &recipient_x25519_secret, "recipientX25519Secret")?;
        let sender_pub = get_bytes(env, &sender_ed25519_pub, "senderEd25519Pub")?;
        let expected_sender =
            get_string(env, &expected_sender_device_id, "expectedSenderDeviceId")?;
        let plaintext = Zeroizing::new(
            uniffi_api::open_preview(&sealed, &secret, &sender_pub, &expected_sender)
                .map_err(err_str)?,
        );
        env.byte_array_from_slice(&plaintext)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeSignRelayRequest`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeSignRelayRequest<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    device_id: JString<'local>,
    ed25519_seed: JByteArray<'local>,
    method: JString<'local>,
    request_uri: JString<'local>,
    timestamp_ms: jlong,
    body: JByteArray<'local>,
) -> jobject {
    jni_guard_ptr(&mut env, |env| {
        let device_id = get_string(env, &device_id, "deviceId")?;
        let seed = get_secret_bytes(env, &ed25519_seed, "ed25519Seed")?;
        let method = get_string(env, &method, "method")?;
        let request_uri = get_string(env, &request_uri, "requestUri")?;
        let body = get_bytes(env, &body, "body")?;
        let headers = uniffi_api::sign_relay_request(
            &device_id,
            &seed,
            &method,
            &request_uri,
            timestamp_ms,
            &body,
        )
        .map_err(err_str)?;

        let map = env
            .new_object("java/util/HashMap", "()V", &[])
            .map_err(|e| format!("HashMap construction failed: {e}"))?;
        for (k, v) in headers.pairs() {
            let jk = env.new_string(k).map_err(|e| e.to_string())?;
            let jv = env.new_string(v).map_err(|e| e.to_string())?;
            env.call_method(
                &map,
                "put",
                "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
                &[JValue::Object(&jk), JValue::Object(&jv)],
            )
            .map_err(|e| format!("HashMap.put failed: {e}"))?;
        }
        Ok(map.into_raw())
    })
}

/// JNI export for `WaylodeRustBridge.nativeTunnelInitiatorNew`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelInitiatorNew<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    local_x25519_secret: JByteArray<'local>,
    remote_cert_json: JString<'local>,
    identity_pub_ed25519: JByteArray<'local>,
    revocations_json: JString<'local>,
    min_revocation_version: jlong,
    now_sec: jlong,
    stream_id: JString<'local>,
    host_epoch: jlong,
) -> jobject {
    jni_guard_ptr(&mut env, |env| {
        let secret = get_secret_bytes(env, &local_x25519_secret, "localX25519Secret")?;
        let remote_cert_json = get_string(env, &remote_cert_json, "remoteCertJson")?;
        let identity_pub = get_bytes(env, &identity_pub_ed25519, "identityPubEd25519")?;
        let revocations_json = get_optional_string(env, &revocations_json, "revocationsJson")?;
        let min_rev = u64::try_from(min_revocation_version)
            .map_err(|_| "minRevocationVersion must be non-negative".to_string())?;
        let stream_id = get_string(env, &stream_id, "streamId")?;
        let epoch =
            u64::try_from(host_epoch).map_err(|_| "hostEpoch must be non-negative".to_string())?;

        let mut hs = uniffi_api::tunnel_initiator_new(
            &secret,
            &remote_cert_json,
            &identity_pub,
            revocations_json.as_deref(),
            min_rev,
            now_sec,
            &stream_id,
            epoch,
        )
        .map_err(err_str)?;
        let msg1 = hs.write_message(&[]).map_err(err_str)?;
        let handle = handles::insert_handshake(hs).map_err(err_str)?;
        make_kotlin_pair(env, handle, &msg1)
    })
}

/// JNI export for `WaylodeRustBridge.nativeTunnelHandshakeComplete`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelHandshakeComplete<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handshake_handle: jlong,
    msg2: JByteArray<'local>,
) -> jobject {
    jni_guard_ptr(&mut env, |env| {
        let id = u64::try_from(handshake_handle)
            .map_err(|_| "invalid negative NoiseHandshake handle".to_string())?;
        let mut hs = handles::take_handshake(id)
            .map_err(err_str)?
            .ok_or_else(|| "invalid or already-freed NoiseHandshake handle".to_string())?;
        let msg2_bytes = get_bytes(env, &msg2, "msg2")?;
        let _ = hs.read_message(&msg2_bytes).map_err(err_str)?;
        let session = hs.into_transport().map_err(err_str)?;
        let hash = session.handshake_hash().to_vec();
        let session_handle = handles::insert_tunnel(session).map_err(err_str)?;
        make_kotlin_pair(env, session_handle, &hash)
    })
}

/// JNI export for `WaylodeRustBridge.nativeTunnelHandshakeFree`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelHandshakeFree<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handshake_handle: jlong,
) {
    jni_guard_unit(&mut env, |_env| {
        if let Ok(id) = u64::try_from(handshake_handle) {
            handles::free_handshake(id);
        }
        Ok(())
    });
}

/// JNI export for `WaylodeRustBridge.nativeTunnelEncrypt`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelEncrypt<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    plaintext: JByteArray<'local>,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let id = u64::try_from(handle)
            .map_err(|_| "invalid negative TunnelSession handle".to_string())?;
        let plaintext_bytes = get_bytes(env, &plaintext, "plaintext")?;
        let ct = handles::with_tunnel_mut(id, |s| uniffi_api::tunnel_encrypt(s, &plaintext_bytes))
            .map_err(err_str)?
            .ok_or_else(|| "invalid or already-freed TunnelSession handle".to_string())?;
        env.byte_array_from_slice(&ct)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeTunnelDecrypt`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelDecrypt<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    ciphertext: JByteArray<'local>,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let id = u64::try_from(handle)
            .map_err(|_| "invalid negative TunnelSession handle".to_string())?;
        let ciphertext_bytes = get_bytes(env, &ciphertext, "ciphertext")?;
        let plain = Zeroizing::new(
            handles::with_tunnel_mut(id, |s| uniffi_api::tunnel_decrypt(s, &ciphertext_bytes))
                .map_err(err_str)?
                .ok_or_else(|| "invalid or already-freed TunnelSession handle".to_string())?,
        );
        env.byte_array_from_slice(&plain)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeTunnelFree`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelFree<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    jni_guard_unit(&mut env, |_env| {
        if let Ok(id) = u64::try_from(handle) {
            handles::free_tunnel(id);
        }
        Ok(())
    });
}

/// JNI export for `WaylodeRustBridge.nativeDeriveEd25519Public`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeDeriveEd25519Public<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    secret: JByteArray<'local>,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let seed = get_secret_bytes(env, &secret, "secret")?;
        let pubkey = uniffi_api::derive_ed25519_public(&seed).map_err(err_str)?;
        env.byte_array_from_slice(&pubkey)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}

/// JNI export for `WaylodeRustBridge.nativeDeriveX25519Public`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeDeriveX25519Public<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    secret: JByteArray<'local>,
) -> jbyteArray {
    jni_guard_ptr(&mut env, |env| {
        let secret_bytes = get_secret_bytes(env, &secret, "secret")?;
        let pubkey = uniffi_api::derive_x25519_public(&secret_bytes).map_err(err_str)?;
        env.byte_array_from_slice(&pubkey)
            .map(JByteArray::into_raw)
            .map_err(|e| e.to_string())
    })
}
