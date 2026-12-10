//! Hand-written C ABI (`extern "C"`) exports for iOS (`WaylodeProtocolFFI`) and native C/Swift
//! callers, with `cbindgen`-compatible signatures.
//!
//! Security & memory-safety invariants:
//! - Every `extern "C"` entry point catches Rust panics with [`std::panic::catch_unwind`].
//! - Every pointer, length, and UTF-8 string is validated before dereferencing.
//! - Sensitive key inputs are copied into [`zeroize::Zeroizing`] buffers before use.
//! - Returned [`WaylodeByteBuf`] buffers are zeroized inside [`waylode_byte_buf_free`] before
//!   deallocation.
//! - Opaque handles ([`WaylodeNoiseHandshake`] and [`WaylodeTunnelSession`]) are backed by
//!   synchronized tables in [`crate::handles`], making double-free and use-after-free impossible.

use crate::error::ProtocolError;
use crate::handles;
use crate::uniffi_api;
use crate::wire::ApprovalDecisionKind;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use zeroize::{Zeroize, Zeroizing};

/// Structured C ABI status code returned by every fallible `waylode_*` function.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylodeStatus {
    /// Operation succeeded.
    Ok = 0,
    /// Input failed boundary, syntax, or invariant validation.
    InvalidInput = 1,
    /// Wire payload or frame exceeded its maximum allowed size.
    TooLarge = 2,
    /// Wire payload could not be parsed or contained unexpected trailing bytes.
    Malformed = 3,
    /// Cryptographic signature verification failed.
    BadSignature = 4,
    /// Certificate, decision, or revocation list has expired.
    Expired = 5,
    /// Certificate or decision is not yet valid.
    NotYetValid = 6,
    /// Device has been revoked by a signed revocation list.
    Revoked = 7,
    /// Certificate TTL exceeds the 30-day maximum.
    CertTtlExceeded = 8,
    /// Revocation list version regressed.
    RevocationRollback = 9,
    /// Noise handshake or transport operation failed.
    Noise = 10,
    /// Replay, duplicate, or out-of-order frame detected.
    ReplayDetected = 11,
    /// Tunnel session reached its frame limit and must rekey.
    RekeyRequired = 12,
    /// Authenticated encryption or decryption failed.
    Aead = 13,
    /// OS randomness source failed.
    Rng = 14,
    /// Approval or steering binding mismatch.
    BindingMismatch = 15,
    /// JSON serialization or deserialization failed.
    Json = 16,
    /// JSON contains a non-canonical number (approve at desk only).
    NonCanonicalNumber = 17,
    /// A required C pointer argument was null.
    NullPointer = 18,
    /// A C string argument was not valid UTF-8.
    InvalidUtf8 = 19,
    /// An opaque handshake or tunnel handle was null, unknown, or already freed.
    InvalidHandle = 20,
    /// An unexpected Rust panic was caught at the FFI boundary.
    InternalPanic = 21,
}

/// Owned byte buffer allocated by Rust and returned across the C ABI.
///
/// Must be freed exactly once with [`waylode_byte_buf_free`].
#[repr(C)]
#[derive(Debug)]
pub struct WaylodeByteBuf {
    /// Pointer to the first byte, or null when empty.
    pub ptr: *mut u8,
    /// Number of initialized bytes.
    pub len: usize,
    /// Allocated capacity in bytes.
    pub cap: usize,
}

impl WaylodeByteBuf {
    /// Returns an empty null buffer.
    pub const fn empty() -> Self {
        Self {
            ptr: ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    fn from_vec(mut v: Vec<u8>) -> Self {
        if v.is_empty() {
            return Self::empty();
        }
        v.shrink_to_fit();
        let ptr = v.as_mut_ptr();
        let len = v.len();
        let cap = v.capacity();
        std::mem::forget(v);
        Self { ptr, len, cap }
    }
}

/// Owned relay authentication headers returned by [`waylode_sign_relay_request`].
///
/// Must be freed with [`waylode_relay_auth_headers_free`].
#[repr(C)]
#[derive(Debug)]
pub struct WaylodeRelayAuthHeaders {
    /// `X-GitPulse-Device` value (NUL-terminated UTF-8).
    pub device: *mut c_char,
    /// `X-GitPulse-Timestamp` value (NUL-terminated UTF-8).
    pub timestamp: *mut c_char,
    /// `X-GitPulse-Signature` value (NUL-terminated UTF-8).
    pub signature: *mut c_char,
}

impl WaylodeRelayAuthHeaders {
    /// Returns a zeroed/null header struct.
    pub const fn empty() -> Self {
        Self {
            device: ptr::null_mut(),
            timestamp: ptr::null_mut(),
            signature: ptr::null_mut(),
        }
    }
}

/// Opaque handle representing an in-progress Noise `IK` handshake.
///
/// Never dereferenced in C/Swift; backed by a synchronized Rust table.
#[repr(C)]
pub struct WaylodeNoiseHandshake {
    _private: [u8; 0],
}

/// Opaque handle representing an established Noise `IK` transport session.
///
/// Never dereferenced in C/Swift; backed by a synchronized Rust table.
#[repr(C)]
pub struct WaylodeTunnelSession {
    _private: [u8; 0],
}

struct FfiErr {
    status: WaylodeStatus,
    message: String,
}

impl FfiErr {
    fn new(status: WaylodeStatus, msg: impl Into<String>) -> Self {
        Self {
            status,
            message: msg.into(),
        }
    }
}

impl From<ProtocolError> for FfiErr {
    fn from(err: ProtocolError) -> Self {
        let status = match &err {
            ProtocolError::InvalidInput(_) => WaylodeStatus::InvalidInput,
            ProtocolError::TooLarge(_) => WaylodeStatus::TooLarge,
            ProtocolError::Malformed(_) => WaylodeStatus::Malformed,
            ProtocolError::BadSignature(_) => WaylodeStatus::BadSignature,
            ProtocolError::Expired(_) => WaylodeStatus::Expired,
            ProtocolError::NotYetValid(_) => WaylodeStatus::NotYetValid,
            ProtocolError::Revoked(_) => WaylodeStatus::Revoked,
            ProtocolError::CertTtlExceeded => WaylodeStatus::CertTtlExceeded,
            ProtocolError::RevocationRollback { .. } => WaylodeStatus::RevocationRollback,
            ProtocolError::Noise(_) => WaylodeStatus::Noise,
            ProtocolError::ReplayDetected { .. } => WaylodeStatus::ReplayDetected,
            ProtocolError::RekeyRequired { .. } => WaylodeStatus::RekeyRequired,
            ProtocolError::Aead(_) => WaylodeStatus::Aead,
            ProtocolError::Rng(_) => WaylodeStatus::Rng,
            ProtocolError::BindingMismatch(_) => WaylodeStatus::BindingMismatch,
            ProtocolError::Json(_) => WaylodeStatus::Json,
            ProtocolError::NonCanonicalNumber(_) => WaylodeStatus::NonCanonicalNumber,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

fn id_to_handshake_ptr(id: u64) -> *mut WaylodeNoiseHandshake {
    (id as usize) as *mut WaylodeNoiseHandshake
}

fn handshake_ptr_to_id(ptr: *mut WaylodeNoiseHandshake) -> u64 {
    (ptr as usize) as u64
}

fn id_to_tunnel_ptr(id: u64) -> *mut WaylodeTunnelSession {
    (id as usize) as *mut WaylodeTunnelSession
}

fn tunnel_ptr_to_id(ptr: *mut WaylodeTunnelSession) -> u64 {
    (ptr as usize) as u64
}

fn into_c_string(s: &str) -> *mut c_char {
    match CString::new(s) {
        Ok(cs) => cs.into_raw(),
        Err(_) => {
            let sanitized = s.replace('\0', " ");
            CString::new(sanitized)
                .map(CString::into_raw)
                .unwrap_or(ptr::null_mut())
        }
    }
}

unsafe fn write_err(out_err: *mut *mut c_char, msg: &str) {
    if !out_err.is_null() {
        *out_err = into_c_string(msg);
    }
}

unsafe fn clear_err(out_err: *mut *mut c_char) {
    if !out_err.is_null() {
        *out_err = ptr::null_mut();
    }
}

unsafe fn read_c_str<'a>(ptr: *const c_char, name: &str) -> Result<&'a str, FfiErr> {
    if ptr.is_null() {
        return Err(FfiErr::new(
            WaylodeStatus::NullPointer,
            format!("{name} pointer is null"),
        ));
    }
    CStr::from_ptr(ptr).to_str().map_err(|_| {
        FfiErr::new(
            WaylodeStatus::InvalidUtf8,
            format!("{name} is not valid UTF-8"),
        )
    })
}

unsafe fn read_optional_c_str<'a>(
    ptr: *const c_char,
    name: &str,
) -> Result<Option<&'a str>, FfiErr> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = CStr::from_ptr(ptr).to_str().map_err(|_| {
        FfiErr::new(
            WaylodeStatus::InvalidUtf8,
            format!("{name} is not valid UTF-8"),
        )
    })?;
    if s.is_empty() {
        Ok(None)
    } else {
        Ok(Some(s))
    }
}

unsafe fn read_bytes<'a>(ptr: *const u8, len: usize, name: &str) -> Result<&'a [u8], FfiErr> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(FfiErr::new(
            WaylodeStatus::NullPointer,
            format!("{name} pointer is null with non-zero length {len}"),
        ));
    }
    Ok(std::slice::from_raw_parts(ptr, len))
}

unsafe fn read_secret_bytes(
    ptr: *const u8,
    len: usize,
    name: &str,
) -> Result<Zeroizing<Vec<u8>>, FfiErr> {
    let slice = read_bytes(ptr, len, name)?;
    Ok(Zeroizing::new(slice.to_vec()))
}

fn parse_decision_kind(decision: &str) -> Result<ApprovalDecisionKind, FfiErr> {
    match decision {
        "allow_once" => Ok(ApprovalDecisionKind::AllowOnce),
        "deny" => Ok(ApprovalDecisionKind::Deny),
        "deny_and_interrupt" => Ok(ApprovalDecisionKind::DenyAndInterrupt),
        _ => Err(FfiErr::new(
            WaylodeStatus::InvalidInput,
            format!("invalid approval decision: {decision}"),
        )),
    }
}

unsafe fn ffi_guard(
    out_err: *mut *mut c_char,
    f: impl FnOnce() -> Result<(), FfiErr>,
) -> WaylodeStatus {
    clear_err(out_err);
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => WaylodeStatus::Ok,
        Ok(Err(err)) => {
            write_err(out_err, &err.message);
            err.status
        }
        Err(_) => {
            write_err(out_err, "unexpected Rust panic caught across C ABI");
            WaylodeStatus::InternalPanic
        }
    }
}

// ---------------------------------------------------------------------------
// Memory management free functions
// ---------------------------------------------------------------------------

/// Frees a NUL-terminated string allocated by `waylode_*` C ABI functions.
///
/// Safe no-op if `ptr` is null.
///
/// # Safety
/// `ptr` must be null or a pointer previously returned by a `waylode_*` function.
#[no_mangle]
pub unsafe extern "C" fn waylode_string_free(ptr: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !ptr.is_null() {
            let _ = CString::from_raw(ptr);
        }
    }));
}

/// Zeroizes and frees a [`WaylodeByteBuf`] allocated by `waylode_*` C ABI functions.
///
/// Safe no-op if `buf.ptr` is null or `buf.cap == 0`.
///
/// # Safety
/// `buf` must be empty/zeroed or a [`WaylodeByteBuf`] previously returned by a `waylode_*` function.
#[no_mangle]
pub unsafe extern "C" fn waylode_byte_buf_free(buf: WaylodeByteBuf) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !buf.ptr.is_null() && buf.cap > 0 && buf.len <= buf.cap {
            let mut v = Vec::from_raw_parts(buf.ptr, buf.len, buf.cap);
            v.zeroize();
            drop(v);
        }
    }));
}

/// Frees a [`WaylodeRelayAuthHeaders`] struct returned by [`waylode_sign_relay_request`].
///
/// # Safety
/// Each field must be null or previously allocated by [`waylode_sign_relay_request`].
#[no_mangle]
pub unsafe extern "C" fn waylode_relay_auth_headers_free(headers: WaylodeRelayAuthHeaders) {
    waylode_string_free(headers.device);
    waylode_string_free(headers.timestamp);
    waylode_string_free(headers.signature);
}

// ---------------------------------------------------------------------------
// Canonicalization, approvals, and steering
// ---------------------------------------------------------------------------

/// Computes lowercase hex `input_sha256` from `tool_name`, `tool_input_json`, and `cwd`.
///
/// # Safety
/// All C string pointers must be valid NUL-terminated UTF-8; `out_hex` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_hash_canonical(
    tool_name: *const c_char,
    tool_input_json: *const c_char,
    cwd: *const c_char,
    out_hex: *mut *mut c_char,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_hex.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_hex is null"));
        }
        *out_hex = ptr::null_mut();
        let tool_name = read_c_str(tool_name, "tool_name")?;
        let tool_input_json = read_c_str(tool_input_json, "tool_input_json")?;
        let cwd = read_c_str(cwd, "cwd")?;
        let hex = uniffi_api::hash_canonical(tool_name, tool_input_json, cwd)?;
        *out_hex = into_c_string(&hex);
        Ok(())
    })
}

/// Renders the exact canonical UTF-8 JSON bytes shown in the native approval sheet.
///
/// # Safety
/// All C string pointers must be valid NUL-terminated UTF-8; `out_json` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_render_canonical_tool_input(
    tool_name: *const c_char,
    tool_input_json: *const c_char,
    cwd: *const c_char,
    out_json: *mut *mut c_char,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_json.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_json is null"));
        }
        *out_json = ptr::null_mut();
        let tool_name = read_c_str(tool_name, "tool_name")?;
        let tool_input_json = read_c_str(tool_input_json, "tool_input_json")?;
        let cwd = read_c_str(cwd, "cwd")?;
        let rendered = uniffi_api::render_canonical_tool_input(tool_name, tool_input_json, cwd)?;
        *out_json = into_c_string(&rendered);
        Ok(())
    })
}

/// Builds domain-separated signing bytes for hardware P-256 approval signing.
///
/// # Safety
/// All C string pointers must be valid NUL-terminated UTF-8; `out_bytes` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_build_approval_signing_bytes(
    host_id: *const c_char,
    ticket_id: *const c_char,
    input_sha256: *const c_char,
    decision: *const c_char,
    nonce: *const c_char,
    issued_at: i64,
    expires_at: i64,
    out_bytes: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_bytes.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_bytes is null"));
        }
        *out_bytes = WaylodeByteBuf::empty();
        let host_id = read_c_str(host_id, "host_id")?;
        let ticket_id = read_c_str(ticket_id, "ticket_id")?;
        let input_sha256 = read_c_str(input_sha256, "input_sha256")?;
        let decision = parse_decision_kind(read_c_str(decision, "decision")?)?;
        let nonce = read_c_str(nonce, "nonce")?;
        let bytes = uniffi_api::build_approval_signing_bytes(
            host_id,
            ticket_id,
            input_sha256,
            decision,
            nonce,
            issued_at,
            expires_at,
        )?;
        *out_bytes = WaylodeByteBuf::from_vec(bytes);
        Ok(())
    })
}

/// Computes lowercase hex `SHA-256(utf8(text))` for steering confirmation binding.
///
/// # Safety
/// `text` must be valid NUL-terminated UTF-8; `out_hex` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_hash_steering_text(
    text: *const c_char,
    out_hex: *mut *mut c_char,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_hex.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_hex is null"));
        }
        *out_hex = ptr::null_mut();
        let text = read_c_str(text, "text")?;
        let hex = uniffi_api::hash_steering_text(text);
        *out_hex = into_c_string(&hex);
        Ok(())
    })
}

/// Builds domain-separated signing bytes for hardware P-256 steering confirmation.
///
/// # Safety
/// All C string pointers must be valid NUL-terminated UTF-8; `out_bytes` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_build_steering_signing_bytes(
    host_id: *const c_char,
    session_key: *const c_char,
    request_id: *const c_char,
    expect_route: *const c_char,
    text_sha256: *const c_char,
    nonce: *const c_char,
    issued_at: i64,
    expires_at: i64,
    out_bytes: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_bytes.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_bytes is null"));
        }
        *out_bytes = WaylodeByteBuf::empty();
        let host_id = read_c_str(host_id, "host_id")?;
        let session_key = read_c_str(session_key, "session_key")?;
        let request_id = read_c_str(request_id, "request_id")?;
        let expect_route = read_c_str(expect_route, "expect_route")?;
        let text_sha256 = read_c_str(text_sha256, "text_sha256")?;
        let nonce = read_c_str(nonce, "nonce")?;
        let bytes = uniffi_api::build_steering_signing_bytes(
            host_id,
            session_key,
            request_id,
            expect_route,
            text_sha256,
            nonce,
            issued_at,
            expires_at,
        )?;
        *out_bytes = WaylodeByteBuf::from_vec(bytes);
        Ok(())
    })
}

/// Verifies a signed approval decision JSON against a device certificate, pinned account
/// `IdentityKey` Ed25519 public key, and mandatory revocation list.
///
/// # Safety
/// All input pointers must be valid for their respective lengths; `out_decision` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_verify_approval_decision(
    decision_json: *const c_char,
    cert_json: *const c_char,
    identity_pub_ptr: *const u8,
    identity_pub_len: usize,
    expected_host_id: *const c_char,
    expected_ticket_id: *const c_char,
    expected_input_sha256: *const c_char,
    revocations_json: *const c_char,
    min_revocation_version: u64,
    now_sec: i64,
    out_decision: *mut *mut c_char,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_decision.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_decision is null",
            ));
        }
        *out_decision = ptr::null_mut();
        let decision_json = read_c_str(decision_json, "decision_json")?;
        let cert_json = read_c_str(cert_json, "cert_json")?;
        let identity_pub = read_bytes(identity_pub_ptr, identity_pub_len, "identity_pub_ed25519")?;
        let expected_host_id = read_c_str(expected_host_id, "expected_host_id")?;
        let expected_ticket_id = read_c_str(expected_ticket_id, "expected_ticket_id")?;
        let expected_input_sha256 = read_c_str(expected_input_sha256, "expected_input_sha256")?;
        let revocations_json = read_c_str(revocations_json, "revocations_json")?;
        let kind = uniffi_api::verify_approval_decision(
            decision_json,
            cert_json,
            identity_pub,
            expected_host_id,
            expected_ticket_id,
            expected_input_sha256,
            revocations_json,
            min_revocation_version,
            now_sec,
        )?;
        *out_decision = into_c_string(kind.as_wire_str());
        Ok(())
    })
}

/// Verifies a signed steering confirmation JSON against the exact text, certificate, pinned
/// account `IdentityKey`, and mandatory revocation list.
///
/// # Safety
/// All input pointers must be valid for their respective lengths.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_verify_steering_confirm(
    signed_json: *const c_char,
    text: *const c_char,
    cert_json: *const c_char,
    identity_pub_ptr: *const u8,
    identity_pub_len: usize,
    expected_host_id: *const c_char,
    expected_session_key: *const c_char,
    expected_request_id: *const c_char,
    expected_route: *const c_char,
    revocations_json: *const c_char,
    min_revocation_version: u64,
    now_sec: i64,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        let signed_json = read_c_str(signed_json, "signed_json")?;
        let text = read_c_str(text, "text")?;
        let cert_json = read_c_str(cert_json, "cert_json")?;
        let identity_pub = read_bytes(identity_pub_ptr, identity_pub_len, "identity_pub_ed25519")?;
        let expected_host_id = read_c_str(expected_host_id, "expected_host_id")?;
        let expected_session_key = read_c_str(expected_session_key, "expected_session_key")?;
        let expected_request_id = read_c_str(expected_request_id, "expected_request_id")?;
        let expected_route = read_c_str(expected_route, "expected_route")?;
        let revocations_json = read_c_str(revocations_json, "revocations_json")?;
        uniffi_api::verify_steering_confirm(
            signed_json,
            text,
            cert_json,
            identity_pub,
            expected_host_id,
            expected_session_key,
            expected_request_id,
            expected_route,
            revocations_json,
            min_revocation_version,
            now_sec,
        )?;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Push preview encryption/decryption & relay request signing
// ---------------------------------------------------------------------------

/// Seals a `<= 2 KiB` push preview ciphertext blob.
///
/// # Safety
/// All input pointers must be valid for their respective lengths; `out_sealed` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_seal_preview(
    sender_device_id: *const c_char,
    sender_ed25519_seed_ptr: *const u8,
    sender_ed25519_seed_len: usize,
    recipient_x25519_pub_ptr: *const u8,
    recipient_x25519_pub_len: usize,
    plaintext_ptr: *const u8,
    plaintext_len: usize,
    out_sealed: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_sealed.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_sealed is null",
            ));
        }
        *out_sealed = WaylodeByteBuf::empty();
        let sender_device_id = read_c_str(sender_device_id, "sender_device_id")?;
        let seed = read_secret_bytes(
            sender_ed25519_seed_ptr,
            sender_ed25519_seed_len,
            "sender_ed25519_seed",
        )?;
        let recipient_pub = read_bytes(
            recipient_x25519_pub_ptr,
            recipient_x25519_pub_len,
            "recipient_x25519_pub",
        )?;
        let plaintext = read_bytes(plaintext_ptr, plaintext_len, "plaintext")?;
        let sealed = uniffi_api::seal_preview(sender_device_id, &seed, recipient_pub, plaintext)?;
        *out_sealed = WaylodeByteBuf::from_vec(sealed);
        Ok(())
    })
}

/// Opens and authenticates a `<= 2 KiB` push preview ciphertext blob.
///
/// # Safety
/// All input pointers must be valid for their respective lengths; `out_plaintext` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_open_preview(
    sealed_ptr: *const u8,
    sealed_len: usize,
    recipient_x25519_secret_ptr: *const u8,
    recipient_x25519_secret_len: usize,
    sender_ed25519_pub_ptr: *const u8,
    sender_ed25519_pub_len: usize,
    expected_sender_device_id: *const c_char,
    out_plaintext: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_plaintext.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_plaintext is null",
            ));
        }
        *out_plaintext = WaylodeByteBuf::empty();
        let sealed = read_bytes(sealed_ptr, sealed_len, "sealed_bytes")?;
        let secret = read_secret_bytes(
            recipient_x25519_secret_ptr,
            recipient_x25519_secret_len,
            "recipient_x25519_secret",
        )?;
        let sender_pub = read_bytes(
            sender_ed25519_pub_ptr,
            sender_ed25519_pub_len,
            "sender_ed25519_pub",
        )?;
        let expected_sender_device_id =
            read_c_str(expected_sender_device_id, "expected_sender_device_id")?;
        let plaintext =
            uniffi_api::open_preview(sealed, &secret, sender_pub, expected_sender_device_id)?;
        *out_plaintext = WaylodeByteBuf::from_vec(plaintext);
        Ok(())
    })
}

/// Signs an HTTP or WebSocket upgrade request for `gitpulse-relay`.
///
/// # Safety
/// All input pointers must be valid for their respective lengths; `out_headers` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_sign_relay_request(
    device_id: *const c_char,
    ed25519_seed_ptr: *const u8,
    ed25519_seed_len: usize,
    method: *const c_char,
    request_uri: *const c_char,
    timestamp_ms: i64,
    body_ptr: *const u8,
    body_len: usize,
    out_headers: *mut WaylodeRelayAuthHeaders,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_headers.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_headers is null",
            ));
        }
        *out_headers = WaylodeRelayAuthHeaders::empty();
        let device_id = read_c_str(device_id, "device_id")?;
        let seed = read_secret_bytes(ed25519_seed_ptr, ed25519_seed_len, "ed25519_seed")?;
        let method = read_c_str(method, "method")?;
        let request_uri = read_c_str(request_uri, "request_uri")?;
        let body = read_bytes(body_ptr, body_len, "body")?;
        let headers = uniffi_api::sign_relay_request(
            device_id,
            &seed,
            method,
            request_uri,
            timestamp_ms,
            body,
        )?;
        *out_headers = WaylodeRelayAuthHeaders {
            device: into_c_string(&headers.device_id),
            timestamp: into_c_string(&headers.timestamp_ms.to_string()),
            signature: into_c_string(&headers.signature_b64),
        };
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Public key derivation
// ---------------------------------------------------------------------------

/// Derives the 32-byte Ed25519 public key from a 32-byte Ed25519 seed.
///
/// # Safety
/// `secret_ptr` must be valid for `secret_len` bytes; `out_pub` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_derive_ed25519_public(
    secret_ptr: *const u8,
    secret_len: usize,
    out_pub: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_pub.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_pub is null"));
        }
        *out_pub = WaylodeByteBuf::empty();
        let secret = read_secret_bytes(secret_ptr, secret_len, "ed25519_seed")?;
        let pubkey = uniffi_api::derive_ed25519_public(&secret)?;
        *out_pub = WaylodeByteBuf::from_vec(pubkey);
        Ok(())
    })
}

/// Derives the 32-byte X25519 public key from a 32-byte X25519 secret scalar.
///
/// # Safety
/// `secret_ptr` must be valid for `secret_len` bytes; `out_pub` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_derive_x25519_public(
    secret_ptr: *const u8,
    secret_len: usize,
    out_pub: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_pub.is_null() {
            return Err(FfiErr::new(WaylodeStatus::NullPointer, "out_pub is null"));
        }
        *out_pub = WaylodeByteBuf::empty();
        let secret = read_secret_bytes(secret_ptr, secret_len, "x25519_secret")?;
        let pubkey = uniffi_api::derive_x25519_public(&secret)?;
        *out_pub = WaylodeByteBuf::from_vec(pubkey);
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Noise IK Tunnel Handshake & Transport
// ---------------------------------------------------------------------------

/// Starts a Noise `IK` initiator handshake, writes the empty-payload `msg1`, and returns an
/// opaque [`WaylodeNoiseHandshake`] handle alongside `msg1`.
///
/// `revocations_json` may be null or empty only when `min_revocation_version == 0`.
///
/// # Safety
/// All required pointers must be valid; `out_handshake` and `out_msg1` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_tunnel_initiator_new(
    local_x25519_secret_ptr: *const u8,
    local_x25519_secret_len: usize,
    remote_cert_json: *const c_char,
    identity_pub_ptr: *const u8,
    identity_pub_len: usize,
    revocations_json: *const c_char,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: *const c_char,
    host_epoch: u64,
    out_handshake: *mut *mut WaylodeNoiseHandshake,
    out_msg1: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_handshake.is_null() || out_msg1.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_handshake or out_msg1 is null",
            ));
        }
        *out_handshake = ptr::null_mut();
        *out_msg1 = WaylodeByteBuf::empty();

        let secret = read_secret_bytes(
            local_x25519_secret_ptr,
            local_x25519_secret_len,
            "local_x25519_secret",
        )?;
        let remote_cert_json = read_c_str(remote_cert_json, "remote_cert_json")?;
        let identity_pub = read_bytes(identity_pub_ptr, identity_pub_len, "identity_pub_ed25519")?;
        let revocations_json = read_optional_c_str(revocations_json, "revocations_json")?;
        let stream_id = read_c_str(stream_id, "stream_id")?;

        let mut handshake = uniffi_api::tunnel_initiator_new(
            &secret,
            remote_cert_json,
            identity_pub,
            revocations_json,
            min_revocation_version,
            now_sec,
            stream_id,
            host_epoch,
        )?;
        let msg1 = handshake.write_message(&[])?;
        let id = handles::insert_handshake(handshake)?;
        *out_handshake = id_to_handshake_ptr(id);
        *out_msg1 = WaylodeByteBuf::from_vec(msg1);
        Ok(())
    })
}

/// Starts a Noise `IK` responder handshake, reads `msg1`, writes empty-payload `msg2`, and
/// transitions directly to an established [`WaylodeTunnelSession`] handle.
///
/// # Safety
/// All required pointers must be valid; `out_session`, `out_msg2`, and `out_handshake_hash` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_tunnel_responder_accept(
    local_x25519_secret_ptr: *const u8,
    local_x25519_secret_len: usize,
    expected_initiator_cert_json: *const c_char,
    identity_pub_ptr: *const u8,
    identity_pub_len: usize,
    revocations_json: *const c_char,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: *const c_char,
    host_epoch: u64,
    msg1_ptr: *const u8,
    msg1_len: usize,
    out_session: *mut *mut WaylodeTunnelSession,
    out_msg2: *mut WaylodeByteBuf,
    out_handshake_hash: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_session.is_null() || out_msg2.is_null() || out_handshake_hash.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_session, out_msg2, or out_handshake_hash is null",
            ));
        }
        *out_session = ptr::null_mut();
        *out_msg2 = WaylodeByteBuf::empty();
        *out_handshake_hash = WaylodeByteBuf::empty();

        let secret = read_secret_bytes(
            local_x25519_secret_ptr,
            local_x25519_secret_len,
            "local_x25519_secret",
        )?;
        let cert_json = read_c_str(expected_initiator_cert_json, "expected_initiator_cert_json")?;
        let identity_pub = read_bytes(identity_pub_ptr, identity_pub_len, "identity_pub_ed25519")?;
        let revocations_json = read_optional_c_str(revocations_json, "revocations_json")?;
        let stream_id = read_c_str(stream_id, "stream_id")?;
        let msg1 = read_bytes(msg1_ptr, msg1_len, "msg1")?;

        let mut responder = uniffi_api::tunnel_responder_new(
            &secret,
            cert_json,
            identity_pub,
            revocations_json,
            min_revocation_version,
            now_sec,
            stream_id,
            host_epoch,
        )?;
        let _ = responder.read_message(msg1)?;
        let msg2 = responder.write_message(&[])?;
        let session = responder.into_transport()?;
        let hash = session.handshake_hash().to_vec();
        let id = handles::insert_tunnel(session)?;
        *out_session = id_to_tunnel_ptr(id);
        *out_msg2 = WaylodeByteBuf::from_vec(msg2);
        *out_handshake_hash = WaylodeByteBuf::from_vec(hash);
        Ok(())
    })
}

/// Completes a pending Noise `IK` initiator handshake by consuming `handshake`, verifying `msg2`,
/// and transitioning into an established [`WaylodeTunnelSession`] handle.
///
/// The `handshake` handle is always consumed (freed) regardless of success or failure.
///
/// # Safety
/// `msg2_ptr` must be valid for `msg2_len` bytes; `out_session` and `out_handshake_hash` must be non-null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn waylode_tunnel_handshake_complete(
    handshake: *mut WaylodeNoiseHandshake,
    msg2_ptr: *const u8,
    msg2_len: usize,
    out_session: *mut *mut WaylodeTunnelSession,
    out_handshake_hash: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_session.is_null() || out_handshake_hash.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_session or out_handshake_hash is null",
            ));
        }
        *out_session = ptr::null_mut();
        *out_handshake_hash = WaylodeByteBuf::empty();

        let id = handshake_ptr_to_id(handshake);
        let mut hs = handles::take_handshake(id)?.ok_or_else(|| {
            FfiErr::new(
                WaylodeStatus::InvalidHandle,
                "invalid or already-freed NoiseHandshake handle",
            )
        })?;
        let msg2 = read_bytes(msg2_ptr, msg2_len, "msg2")?;
        let _ = hs.read_message(msg2)?;
        let session = hs.into_transport()?;
        let hash = session.handshake_hash().to_vec();
        let session_id = handles::insert_tunnel(session)?;
        *out_session = id_to_tunnel_ptr(session_id);
        *out_handshake_hash = WaylodeByteBuf::from_vec(hash);
        Ok(())
    })
}

/// Frees a pending [`WaylodeNoiseHandshake`] handle.
///
/// Safe no-op if `handshake` is null or has already been freed/completed.
///
/// # Safety
/// `handshake` is an opaque table ID and is never dereferenced.
#[no_mangle]
pub unsafe extern "C" fn waylode_tunnel_handshake_free(handshake: *mut WaylodeNoiseHandshake) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        handles::free_handshake(handshake_ptr_to_id(handshake));
    }));
}

/// Encrypts `plaintext` on an established [`WaylodeTunnelSession`].
///
/// # Safety
/// `plaintext_ptr` must be valid for `plaintext_len` bytes; `out_ciphertext` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_tunnel_encrypt(
    session: *mut WaylodeTunnelSession,
    plaintext_ptr: *const u8,
    plaintext_len: usize,
    out_ciphertext: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_ciphertext.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_ciphertext is null",
            ));
        }
        *out_ciphertext = WaylodeByteBuf::empty();
        let plaintext = read_bytes(plaintext_ptr, plaintext_len, "plaintext")?;
        let id = tunnel_ptr_to_id(session);
        let ct = handles::with_tunnel_mut(id, |s| uniffi_api::tunnel_encrypt(s, plaintext))?
            .ok_or_else(|| {
                FfiErr::new(
                    WaylodeStatus::InvalidHandle,
                    "invalid or already-freed TunnelSession handle",
                )
            })?;
        *out_ciphertext = WaylodeByteBuf::from_vec(ct);
        Ok(())
    })
}

/// Decrypts a framed ciphertext payload on an established [`WaylodeTunnelSession`].
///
/// # Safety
/// `ciphertext_ptr` must be valid for `ciphertext_len` bytes; `out_plaintext` must be non-null.
#[no_mangle]
pub unsafe extern "C" fn waylode_tunnel_decrypt(
    session: *mut WaylodeTunnelSession,
    ciphertext_ptr: *const u8,
    ciphertext_len: usize,
    out_plaintext: *mut WaylodeByteBuf,
    out_err: *mut *mut c_char,
) -> WaylodeStatus {
    ffi_guard(out_err, || {
        if out_plaintext.is_null() {
            return Err(FfiErr::new(
                WaylodeStatus::NullPointer,
                "out_plaintext is null",
            ));
        }
        *out_plaintext = WaylodeByteBuf::empty();
        let ciphertext = read_bytes(ciphertext_ptr, ciphertext_len, "ciphertext")?;
        let id = tunnel_ptr_to_id(session);
        let plain = handles::with_tunnel_mut(id, |s| uniffi_api::tunnel_decrypt(s, ciphertext))?
            .ok_or_else(|| {
                FfiErr::new(
                    WaylodeStatus::InvalidHandle,
                    "invalid or already-freed TunnelSession handle",
                )
            })?;
        *out_plaintext = WaylodeByteBuf::from_vec(plain);
        Ok(())
    })
}

/// Frees an established [`WaylodeTunnelSession`] handle.
///
/// Safe no-op if `session` is null or has already been freed.
///
/// # Safety
/// `session` is an opaque table ID and is never dereferenced.
#[no_mangle]
pub unsafe extern "C" fn waylode_tunnel_free(session: *mut WaylodeTunnelSession) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        handles::free_tunnel(tunnel_ptr_to_id(session));
    }));
}
