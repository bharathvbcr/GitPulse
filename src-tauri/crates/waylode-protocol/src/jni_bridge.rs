//! Direct Rust JNI bridge for Android (`com.gitpulse.crypto.WaylodeRustBridge`).
//!
//! Exports all 16 `Java_com_gitpulse_crypto_WaylodeRustBridge_*` symbols declared as
//! `external fun` in `apps/mobile/modules/waylode-crypto/android/.../WaylodeRustBridge.kt`,
//! eliminating JNA runtime overhead on Android.
//!
//! Security and safety invariants:
//! - Every entry point wraps execution in [`std::panic::catch_unwind`] so a Rust panic
//!   never unwinds across the JNI boundary.
//! - Every [`ProtocolError`] is translated into a Java exception carrying the variant tag.
//! - Opaque `jlong` handles for [`NoiseHandshake`] and [`TunnelSession`] are managed by
//!   thread-safe monotonic ID registries rather than raw pointer casts, preventing
//!   use-after-free and rejecting double-free attempts.
//! - All secret byte arrays crossing JNI are copied into [`zeroize::Zeroizing`] buffers
//!   so raw key material is scrubbed on drop.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, OnceLock};

use jni::objects::{JByteArray, JObject, JString, JValue};
use jni::sys::{jbyteArray, jlong, jobject, jstring};
use jni::JNIEnv;
use zeroize::Zeroizing;

use crate::crypto::{self, NoiseHandshake, TunnelSession, MAX_TUNNEL_PLAINTEXT_BYTES};
use crate::error::{ProtocolError, Result};
use crate::uniffi_api;
use crate::wire::{ApprovalDecisionKind, MAX_PREVIEW_CT_BYTES};

/// Maximum framed tunnel ciphertext size (8-byte sequence header + Noise 65535-byte message limit).
const MAX_TUNNEL_CIPHERTEXT_BYTES: usize = 8 + 65_535;
/// Maximum Noise IK handshake message size (Noise 65535-byte message limit).
const MAX_NOISE_HANDSHAKE_MSG_BYTES: usize = 65_535;

struct HandleRegistry<T> {
    next_id: i64,
    entries: HashMap<i64, T>,
}

impl<T> HandleRegistry<T> {
    fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
        }
    }

    fn insert(&mut self, value: T) -> Result<i64> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| ProtocolError::Noise("JNI handle registry exhausted".to_string()))?;
        self.entries.insert(id, value);
        Ok(id)
    }

    fn remove(&mut self, id: i64) -> Option<T> {
        if id <= 0 {
            return None;
        }
        self.entries.remove(&id)
    }
}

fn handshake_registry() -> &'static Mutex<HandleRegistry<NoiseHandshake>> {
    static REGISTRY: OnceLock<Mutex<HandleRegistry<NoiseHandshake>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HandleRegistry::new()))
}

fn session_registry() -> &'static Mutex<HandleRegistry<Arc<Mutex<TunnelSession>>>> {
    static REGISTRY: OnceLock<Mutex<HandleRegistry<Arc<Mutex<TunnelSession>>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HandleRegistry::new()))
}

/// Inserts a [`NoiseHandshake`] into the thread-safe handle registry and returns its opaque ID.
pub(crate) fn register_handshake(hs: NoiseHandshake) -> Result<i64> {
    let mut guard = handshake_registry()
        .lock()
        .map_err(|_| ProtocolError::Noise("handshake registry lock poisoned".to_string()))?;
    guard.insert(hs)
}

/// Removes a [`NoiseHandshake`] from the handle registry, rejecting unknown or already-freed IDs.
pub(crate) fn take_handshake(handle: i64) -> Result<NoiseHandshake> {
    let mut guard = handshake_registry()
        .lock()
        .map_err(|_| ProtocolError::Noise("handshake registry lock poisoned".to_string()))?;
    guard.remove(handle).ok_or_else(|| {
        ProtocolError::InvalidInput(format!(
            "unknown or already-freed NoiseHandshake handle: {handle}"
        ))
    })
}

/// Inserts a [`TunnelSession`] into the thread-safe handle registry and returns its opaque ID.
pub(crate) fn register_session(session: TunnelSession) -> Result<i64> {
    let mut guard = session_registry()
        .lock()
        .map_err(|_| ProtocolError::Noise("session registry lock poisoned".to_string()))?;
    guard.insert(Arc::new(Mutex::new(session)))
}

/// Clones the `Arc` for an active [`TunnelSession`], rejecting unknown or freed handles.
pub(crate) fn lookup_session(handle: i64) -> Result<Arc<Mutex<TunnelSession>>> {
    if handle <= 0 {
        return Err(ProtocolError::InvalidInput(format!(
            "unknown or already-freed TunnelSession handle: {handle}"
        )));
    }
    let guard = session_registry()
        .lock()
        .map_err(|_| ProtocolError::Noise("session registry lock poisoned".to_string()))?;
    guard.entries.get(&handle).cloned().ok_or_else(|| {
        ProtocolError::InvalidInput(format!(
            "unknown or already-freed TunnelSession handle: {handle}"
        ))
    })
}

/// Removes a [`TunnelSession`] from the handle registry, rejecting unknown or already-freed IDs.
pub(crate) fn remove_session(handle: i64) -> Result<()> {
    let mut guard = session_registry()
        .lock()
        .map_err(|_| ProtocolError::Noise("session registry lock poisoned".to_string()))?;
    guard.remove(handle).map(|_| ()).ok_or_else(|| {
        ProtocolError::InvalidInput(format!(
            "unknown or already-freed TunnelSession handle: {handle}"
        ))
    })
}

fn protocol_error_java_class(err: &ProtocolError) -> (&'static str, &'static str) {
    match err {
        ProtocolError::InvalidInput(_) => ("java/lang/IllegalArgumentException", "InvalidInput"),
        ProtocolError::TooLarge(_) => ("java/lang/IllegalArgumentException", "TooLarge"),
        ProtocolError::Malformed(_) => ("java/lang/IllegalArgumentException", "Malformed"),
        ProtocolError::Json(_) => ("java/lang/IllegalArgumentException", "Json"),
        ProtocolError::NonCanonicalNumber(_) => {
            ("java/lang/IllegalArgumentException", "NonCanonicalNumber")
        }
        ProtocolError::BadSignature(_) => ("java/lang/SecurityException", "BadSignature"),
        ProtocolError::Expired(_) => ("java/lang/SecurityException", "Expired"),
        ProtocolError::NotYetValid(_) => ("java/lang/SecurityException", "NotYetValid"),
        ProtocolError::Revoked(_) => ("java/lang/SecurityException", "Revoked"),
        ProtocolError::CertTtlExceeded => ("java/lang/SecurityException", "CertTtlExceeded"),
        ProtocolError::RevocationRollback { .. } => {
            ("java/lang/SecurityException", "RevocationRollback")
        }
        ProtocolError::ReplayDetected { .. } => ("java/lang/SecurityException", "ReplayDetected"),
        ProtocolError::RekeyRequired { .. } => ("java/lang/SecurityException", "RekeyRequired"),
        ProtocolError::Aead(_) => ("java/lang/SecurityException", "Aead"),
        ProtocolError::BindingMismatch(_) => ("java/lang/SecurityException", "BindingMismatch"),
        ProtocolError::Noise(_) => ("java/lang/IllegalStateException", "Noise"),
        ProtocolError::Rng(_) => ("java/lang/IllegalStateException", "Rng"),
    }
}

fn throw_protocol_error(env: &mut JNIEnv<'_>, err: &ProtocolError) {
    if env.exception_check().unwrap_or(false) {
        return;
    }
    let (class_name, variant) = protocol_error_java_class(err);
    let msg = format!("[ProtocolError::{variant}] {err}");
    let _ = env.throw_new(class_name, msg);
}

fn throw_panic(env: &mut JNIEnv<'_>, payload: Box<dyn std::any::Any + Send>) {
    if env.exception_check().unwrap_or(false) {
        return;
    }
    let detail = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    };
    let _ = env.throw_new(
        "java/lang/RuntimeException",
        format!("Rust panic in waylode-protocol JNI: {detail}"),
    );
}

fn run_jni<T, F>(env: &mut JNIEnv<'_>, default_on_err: T, f: F) -> T
where
    F: FnOnce(&mut JNIEnv<'_>) -> Result<T>,
{
    match catch_unwind(AssertUnwindSafe(|| f(env))) {
        Ok(Ok(value)) => value,
        Ok(Err(err)) => {
            throw_protocol_error(env, &err);
            default_on_err
        }
        Err(panic_payload) => {
            throw_panic(env, panic_payload);
            default_on_err
        }
    }
}

fn get_string(env: &mut JNIEnv<'_>, s: &JString<'_>, field: &str) -> Result<String> {
    if s.is_null() {
        return Err(ProtocolError::InvalidInput(format!("{field} is null")));
    }
    env.get_string(s)
        .map(Into::into)
        .map_err(|e| ProtocolError::InvalidInput(format!("failed to read JNI string {field}: {e}")))
}

fn get_bytes(env: &JNIEnv<'_>, arr: &JByteArray<'_>, field: &str) -> Result<Vec<u8>> {
    if arr.is_null() {
        return Err(ProtocolError::InvalidInput(format!("{field} is null")));
    }
    env.convert_byte_array(arr).map_err(|e| {
        ProtocolError::InvalidInput(format!("failed to read JNI byte array {field}: {e}"))
    })
}

/// Checks the Java `byte[]` length before copying into Rust memory so an oversized
/// peer frame cannot exhaust heap memory prior to protocol validation.
fn get_bytes_bounded(
    env: &JNIEnv<'_>,
    arr: &JByteArray<'_>,
    field: &str,
    max_len: usize,
) -> Result<Vec<u8>> {
    if arr.is_null() {
        return Err(ProtocolError::InvalidInput(format!("{field} is null")));
    }
    let raw_len = env.get_array_length(arr).map_err(|e| {
        ProtocolError::InvalidInput(format!("failed to read JNI byte array length {field}: {e}"))
    })?;
    let len = usize::try_from(raw_len).map_err(|_| {
        ProtocolError::InvalidInput(format!("invalid JNI byte array length for {field}"))
    })?;
    if len > max_len {
        return Err(ProtocolError::TooLarge(format!(
            "{field} exceeds maximum allowed length of {max_len} bytes (got {len})"
        )));
    }
    env.convert_byte_array(arr).map_err(|e| {
        ProtocolError::InvalidInput(format!("failed to read JNI byte array {field}: {e}"))
    })
}

fn get_secret_bytes(
    env: &JNIEnv<'_>,
    arr: &JByteArray<'_>,
    field: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    get_bytes(env, arr, field).map(Zeroizing::new)
}

fn new_jstring(env: &JNIEnv<'_>, value: &str) -> Result<jstring> {
    env.new_string(value)
        .map(|s| s.into_raw())
        .map_err(|e| ProtocolError::Noise(format!("failed to allocate JNI string: {e}")))
}

fn new_jbytearray(env: &JNIEnv<'_>, bytes: &[u8]) -> Result<jbyteArray> {
    env.byte_array_from_slice(bytes)
        .map(|a| a.into_raw())
        .map_err(|e| ProtocolError::Noise(format!("failed to allocate JNI byte array: {e}")))
}

fn parse_decision_kind(raw: &str) -> Result<ApprovalDecisionKind> {
    match raw {
        "allow_once" => Ok(ApprovalDecisionKind::AllowOnce),
        "deny" => Ok(ApprovalDecisionKind::Deny),
        "deny_and_interrupt" => Ok(ApprovalDecisionKind::DenyAndInterrupt),
        _ => Err(ProtocolError::InvalidInput(format!(
            "invalid approval decision '{raw}' (expected allow_once, deny, or deny_and_interrupt)"
        ))),
    }
}

fn non_negative_u64(val: jlong, field: &str) -> Result<u64> {
    u64::try_from(val)
        .map_err(|_| ProtocolError::InvalidInput(format!("{field} must be non-negative")))
}

fn new_kotlin_pair<'local>(env: &mut JNIEnv<'local>, handle: i64, bytes: &[u8]) -> Result<jobject> {
    let boxed_handle = env
        .call_static_method(
            "java/lang/Long",
            "valueOf",
            "(J)Ljava/lang/Long;",
            &[JValue::Long(handle)],
        )
        .map_err(|e| ProtocolError::Noise(format!("Long.valueOf failed: {e}")))?
        .l()
        .map_err(|e| ProtocolError::Noise(format!("Long.valueOf unwrap failed: {e}")))?;
    let byte_arr = env
        .byte_array_from_slice(bytes)
        .map_err(|e| ProtocolError::Noise(format!("byte_array_from_slice failed: {e}")))?;
    let byte_obj: JObject<'local> = byte_arr.into();
    let pair = env
        .new_object(
            "kotlin/Pair",
            "(Ljava/lang/Object;Ljava/lang/Object;)V",
            &[JValue::Object(&boxed_handle), JValue::Object(&byte_obj)],
        )
        .map_err(|e| ProtocolError::Noise(format!("new kotlin/Pair failed: {e}")))?;
    Ok(pair.into_raw())
}

// ---------------------------------------------------------------------------
// 16 Exported JNI Entry Points matching WaylodeRustBridge.kt:L43-L114
// ---------------------------------------------------------------------------

/// JNI entry point for `WaylodeRustBridge.nativeHashCanonical`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeHashCanonical<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    tool_name: JString<'local>,
    tool_input_json: JString<'local>,
    cwd: JString<'local>,
) -> jstring {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let tool_name = get_string(env, &tool_name, "toolName")?;
        let tool_input_json = get_string(env, &tool_input_json, "toolInputJson")?;
        let cwd = get_string(env, &cwd, "cwd")?;
        let hash = uniffi_api::hash_canonical(&tool_name, &tool_input_json, &cwd)?;
        new_jstring(env, &hash)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeRenderCanonicalToolInput`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeRenderCanonicalToolInput<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    tool_name: JString<'local>,
    tool_input_json: JString<'local>,
    cwd: JString<'local>,
) -> jstring {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let tool_name = get_string(env, &tool_name, "toolName")?;
        let tool_input_json = get_string(env, &tool_input_json, "toolInputJson")?;
        let cwd = get_string(env, &cwd, "cwd")?;
        let rendered = uniffi_api::render_canonical_tool_input(&tool_name, &tool_input_json, &cwd)?;
        new_jstring(env, &rendered)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeBuildApprovalSigningBytes`.
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeBuildApprovalSigningBytes<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    host_id: JString<'local>,
    ticket_id: JString<'local>,
    input_sha256: JString<'local>,
    decision: JString<'local>,
    nonce: JString<'local>,
    issued_at: jlong,
    expires_at: jlong,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let host_id = get_string(env, &host_id, "hostId")?;
        let ticket_id = get_string(env, &ticket_id, "ticketId")?;
        let input_sha256 = get_string(env, &input_sha256, "inputSha256")?;
        let decision_str = get_string(env, &decision, "decision")?;
        let decision = parse_decision_kind(&decision_str)?;
        let nonce = get_string(env, &nonce, "nonce")?;
        let bytes = uniffi_api::build_approval_signing_bytes(
            &host_id,
            &ticket_id,
            &input_sha256,
            decision,
            &nonce,
            issued_at,
            expires_at,
        )?;
        new_jbytearray(env, &bytes)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeHashSteeringText`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeHashSteeringText<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    text: JString<'local>,
) -> jstring {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let text = get_string(env, &text, "text")?;
        let hash = uniffi_api::hash_steering_text(&text);
        new_jstring(env, &hash)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeBuildSteeringSigningBytes`.
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeBuildSteeringSigningBytes<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    host_id: JString<'local>,
    session_key: JString<'local>,
    request_id: JString<'local>,
    expect_route: JString<'local>,
    text_sha256: JString<'local>,
    nonce: JString<'local>,
    issued_at: jlong,
    expires_at: jlong,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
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
        )?;
        new_jbytearray(env, &bytes)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeVerifyApprovalDecision`.
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeVerifyApprovalDecision<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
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
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let decision_json = get_string(env, &decision_json, "decisionJson")?;
        let cert_json = get_string(env, &cert_json, "certJson")?;
        let identity_pub = get_bytes(env, &identity_pub_ed25519, "identityPubEd25519")?;
        let expected_host_id = get_string(env, &expected_host_id, "expectedHostId")?;
        let expected_ticket_id = get_string(env, &expected_ticket_id, "expectedTicketId")?;
        let expected_input_sha256 = get_string(env, &expected_input_sha256, "expectedInputSha256")?;
        let revocations_json = get_string(env, &revocations_json, "revocationsJson")?;
        let min_rev = non_negative_u64(min_revocation_version, "minRevocationVersion")?;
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
        )?;
        new_jstring(env, kind.as_wire_str())
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeOpenPreview`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeOpenPreview<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    sealed_bytes: JByteArray<'local>,
    recipient_x25519_secret: JByteArray<'local>,
    sender_ed25519_pub: JByteArray<'local>,
    expected_sender_device_id: JString<'local>,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let sealed = get_bytes_bounded(env, &sealed_bytes, "sealedBytes", MAX_PREVIEW_CT_BYTES)?;
        let secret = get_secret_bytes(env, &recipient_x25519_secret, "recipientX25519Secret")?;
        let sender_pub = get_bytes(env, &sender_ed25519_pub, "senderEd25519Pub")?;
        let expected_sender =
            get_string(env, &expected_sender_device_id, "expectedSenderDeviceId")?;
        let plaintext = Zeroizing::new(uniffi_api::open_preview(
            &sealed,
            &secret,
            &sender_pub,
            &expected_sender,
        )?);
        new_jbytearray(env, &plaintext)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeSignRelayRequest`.
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeSignRelayRequest<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    device_id: JString<'local>,
    ed25519_seed: JByteArray<'local>,
    method: JString<'local>,
    request_uri: JString<'local>,
    timestamp_ms: jlong,
    body: JByteArray<'local>,
) -> jobject {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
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
        )?;

        let map = env
            .new_object("java/util/HashMap", "(I)V", &[JValue::Int(4)])
            .map_err(|e| ProtocolError::Noise(format!("new HashMap failed: {e}")))?;

        for (k, v) in headers.pairs() {
            let jk = env
                .new_string(k)
                .map_err(|e| ProtocolError::Noise(format!("new_string key failed: {e}")))?;
            let jv = env
                .new_string(&v)
                .map_err(|e| ProtocolError::Noise(format!("new_string value failed: {e}")))?;
            let jk_obj: JObject<'_> = jk.into();
            let jv_obj: JObject<'_> = jv.into();
            env.call_method(
                &map,
                "put",
                "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
                &[JValue::Object(&jk_obj), JValue::Object(&jv_obj)],
            )
            .map_err(|e| ProtocolError::Noise(format!("HashMap.put failed: {e}")))?;
        }

        Ok(map.into_raw())
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelInitiatorNew`.
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelInitiatorNew<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    local_x25519_secret: JByteArray<'local>,
    remote_cert_json: JString<'local>,
    identity_pub_ed25519: JByteArray<'local>,
    revocations_json: JString<'local>,
    min_revocation_version: jlong,
    now_sec: jlong,
    stream_id: JString<'local>,
    host_epoch: jlong,
) -> jobject {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let secret = get_secret_bytes(env, &local_x25519_secret, "localX25519Secret")?;
        let remote_cert_json = get_string(env, &remote_cert_json, "remoteCertJson")?;
        let identity_pub = get_bytes(env, &identity_pub_ed25519, "identityPubEd25519")?;
        let revocations_str = get_string(env, &revocations_json, "revocationsJson")?;
        let revocations_opt = if revocations_str.is_empty() {
            None
        } else {
            Some(revocations_str.as_str())
        };
        let min_rev = non_negative_u64(min_revocation_version, "minRevocationVersion")?;
        let stream_id = get_string(env, &stream_id, "streamId")?;
        let epoch = non_negative_u64(host_epoch, "hostEpoch")?;

        let mut handshake = uniffi_api::tunnel_initiator_new(
            &secret,
            &remote_cert_json,
            &identity_pub,
            revocations_opt,
            min_rev,
            now_sec,
            &stream_id,
            epoch,
        )?;
        let msg1 = handshake.write_message(&[])?;
        let handle = register_handshake(handshake)?;
        match new_kotlin_pair(env, handle, &msg1) {
            Ok(pair) => Ok(pair),
            Err(e) => {
                let _ = take_handshake(handle);
                Err(e)
            }
        }
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelHandshakeComplete`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelHandshakeComplete<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    handshake_handle: jlong,
    msg2: JByteArray<'local>,
) -> jobject {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let msg2_bytes = get_bytes_bounded(env, &msg2, "msg2", MAX_NOISE_HANDSHAKE_MSG_BYTES)?;
        let mut handshake = take_handshake(handshake_handle)?;
        let _ = handshake.read_message(&msg2_bytes)?;
        let session = handshake.into_transport()?;
        let hash = session.handshake_hash().to_vec();
        let session_handle = register_session(session)?;
        match new_kotlin_pair(env, session_handle, &hash) {
            Ok(pair) => Ok(pair),
            Err(e) => {
                let _ = remove_session(session_handle);
                Err(e)
            }
        }
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelHandshakeFree`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelHandshakeFree<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    handshake_handle: jlong,
) {
    run_jni(&mut env, (), |_env| {
        let _ = take_handshake(handshake_handle)?;
        Ok(())
    });
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelEncrypt`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelEncrypt<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    handle: jlong,
    plaintext: JByteArray<'local>,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let plain = get_bytes_bounded(env, &plaintext, "plaintext", MAX_TUNNEL_PLAINTEXT_BYTES)?;
        let session_arc = lookup_session(handle)?;
        let mut session = session_arc
            .lock()
            .map_err(|_| ProtocolError::Noise("tunnel session lock poisoned".to_string()))?;
        let ct = uniffi_api::tunnel_encrypt(&mut session, &plain)?;
        new_jbytearray(env, &ct)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelDecrypt`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelDecrypt<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    handle: jlong,
    ciphertext: JByteArray<'local>,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let ct = get_bytes_bounded(env, &ciphertext, "ciphertext", MAX_TUNNEL_CIPHERTEXT_BYTES)?;
        let session_arc = lookup_session(handle)?;
        let mut session = session_arc
            .lock()
            .map_err(|_| ProtocolError::Noise("tunnel session lock poisoned".to_string()))?;
        let plain = Zeroizing::new(uniffi_api::tunnel_decrypt(&mut session, &ct)?);
        new_jbytearray(env, &plain)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeTunnelFree`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeTunnelFree<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    handle: jlong,
) {
    run_jni(&mut env, (), |_env| remove_session(handle));
}

/// JNI entry point for `WaylodeRustBridge.nativeDeriveEd25519Public`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeDeriveEd25519Public<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    secret: JByteArray<'local>,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let secret_bytes = get_secret_bytes(env, &secret, "secret")?;
        if secret_bytes.len() != 32 {
            return Err(ProtocolError::InvalidInput(
                "secret must be exactly 32 bytes".to_string(),
            ));
        }
        let mut seed = Zeroizing::new([0u8; 32]);
        seed.copy_from_slice(&secret_bytes);
        let pub_bytes = crypto::ed25519_public_from_secret(&seed);
        new_jbytearray(env, &pub_bytes)
    })
}

/// JNI entry point for `WaylodeRustBridge.nativeDeriveX25519Public`.
#[no_mangle]
pub extern "system" fn Java_com_gitpulse_crypto_WaylodeRustBridge_nativeDeriveX25519Public<
    'local,
>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    secret: JByteArray<'local>,
) -> jbyteArray {
    run_jni(&mut env, std::ptr::null_mut(), |env| {
        let secret_bytes = get_secret_bytes(env, &secret, "secret")?;
        if secret_bytes.len() != 32 {
            return Err(ProtocolError::InvalidInput(
                "secret must be exactly 32 bytes".to_string(),
            ));
        }
        let mut seed = Zeroizing::new([0u8; 32]);
        seed.copy_from_slice(&secret_bytes);
        let pub_bytes = crypto::x25519_public_from_secret(&seed);
        new_jbytearray(env, &pub_bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_registry_rejects_zero_negative_unknown_and_double_free() {
        assert!(take_handshake(0).is_err());
        assert!(take_handshake(-1).is_err());
        assert!(take_handshake(999_999).is_err());
        assert!(remove_session(0).is_err());
        assert!(remove_session(-42).is_err());
        assert!(remove_session(999_999).is_err());
        assert!(lookup_session(0).is_err());
        assert!(lookup_session(999_999).is_err());
    }

    #[test]
    fn protocol_error_classification_covers_all_variants() {
        let (cls, tag) = protocol_error_java_class(&ProtocolError::BadSignature("x".into()));
        assert_eq!(cls, "java/lang/SecurityException");
        assert_eq!(tag, "BadSignature");

        let (cls, tag) =
            protocol_error_java_class(&ProtocolError::NonCanonicalNumber("1e9".into()));
        assert_eq!(cls, "java/lang/IllegalArgumentException");
        assert_eq!(tag, "NonCanonicalNumber");

        let (cls, tag) = protocol_error_java_class(&ProtocolError::Noise("hs".into()));
        assert_eq!(cls, "java/lang/IllegalStateException");
        assert_eq!(tag, "Noise");
    }

    #[test]
    fn handle_registry_full_handshake_encrypt_decrypt_and_double_free_rejection() {
        let host_x = [0x33u8; 32];
        let mobile_x = [0x55u8; 32];
        let host_pub = crypto::x25519_public_from_secret(&host_x);
        let mobile_pub = crypto::x25519_public_from_secret(&mobile_x);

        // 1. Handshake free + double-free rejection
        let discard_hs =
            NoiseHandshake::new_initiator_pinned(&mobile_x, &host_pub, "host:1", 1).unwrap();
        let discard_handle = register_handshake(discard_hs).unwrap();
        assert!(discard_handle > 0);
        assert!(take_handshake(discard_handle).is_ok());
        // Second free must fail closed
        assert!(matches!(
            take_handshake(discard_handle),
            Err(ProtocolError::InvalidInput(_))
        ));

        // 2. Full handshake -> transport -> encrypt -> decrypt -> free -> double-free & UAF rejection
        let mut init_hs =
            NoiseHandshake::new_initiator_pinned(&mobile_x, &host_pub, "host:2", 2).unwrap();
        let mut resp_hs =
            NoiseHandshake::new_responder_pinned(&host_x, &mobile_pub, "host:2", 2).unwrap();

        let msg1 = init_hs.write_message(&[]).unwrap();
        let init_handle = register_handshake(init_hs).unwrap();

        resp_hs.read_message(&msg1).unwrap();
        let msg2 = resp_hs.write_message(&[]).unwrap();
        let mut resp_sess = resp_hs.into_transport().unwrap();

        let mut taken_hs = take_handshake(init_handle).unwrap();
        taken_hs.read_message(&msg2).unwrap();
        let init_sess = taken_hs.into_transport().unwrap();
        let sess_handle = register_session(init_sess).unwrap();

        // Encrypt via registry handle, decrypt on responder
        let ct = {
            let arc = lookup_session(sess_handle).unwrap();
            let mut guard = arc.lock().unwrap();
            uniffi_api::tunnel_encrypt(&mut guard, b"jni-hello").unwrap()
        };
        assert_eq!(resp_sess.decrypt(&ct).unwrap().as_slice(), b"jni-hello");

        // Encrypt on responder, decrypt via registry handle
        let reply_ct = resp_sess.encrypt(b"jni-world").unwrap();
        let reply_pt = {
            let arc = lookup_session(sess_handle).unwrap();
            let mut guard = arc.lock().unwrap();
            uniffi_api::tunnel_decrypt(&mut guard, &reply_ct).unwrap()
        };
        assert_eq!(reply_pt, b"jni-world");

        // Free session, then reject use-after-free and double-free
        remove_session(sess_handle).unwrap();
        assert!(matches!(
            lookup_session(sess_handle),
            Err(ProtocolError::InvalidInput(_))
        ));
        assert!(matches!(
            remove_session(sess_handle),
            Err(ProtocolError::InvalidInput(_))
        ));
    }
}
