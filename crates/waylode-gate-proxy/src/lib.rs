//! Fail-closed verdict relay for remote agent hosts (spec 004, T-21).
//!
//! On a remote SSH host the agent's `PreToolUse` hook asks this proxy for a
//! verdict; the Mac answers over the SSH pipe. The Mac's answer counts only if
//! it verifies. Everything else (no answer, late answer, unsigned, wrong key,
//! replayed, malformed, oversize) is a deny with a specific reason.
//!
//! # No allow, by construction
//!
//! The wire [`Decision`] has no `allow`, and [`Outcome`] has no allow variant.
//! The Mac can add a deny, add an ask, or have no opinion; "no opinion" maps to
//! [`Outcome::NoDecision`], which means the host's own permission rules run.
//! This mirrors the local hooks, which never emit allow.
//!
//! # Frame format
//!
//! `u32` big-endian body length, then that many bytes of UTF-8 JSON. The body
//! length is capped at [`MAX_FRAME`] and checked *before* any allocation.
//!
//! # Canonical signing encoding (`waylode-gate-verdict-v1`)
//!
//! The signature is Ed25519 over these bytes, never over JSON text (so field
//! order and whitespace cannot matter):
//!
//! ```text
//! "waylode-gate-verdict-v1\0"            24-byte domain separator
//! u32be len || session_id (UTF-8)
//! u32be len || nonce      (UTF-8, 64 lowercase hex)
//! u32be len || input_sha256 (UTF-8, 64 lowercase hex)
//! u8 decision            1 = deny, 2 = ask, 3 = no_opinion
//! u32be len || reason (UTF-8)
//! ```
//!
//! Every field is length-prefixed, so no two distinct field tuples share an
//! encoding. The signature is checked with `verify_strict` against the pinned
//! Mac public key; it is hex on the wire (128 chars).

use std::fmt;
use std::io::{Read, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Largest accepted frame body.
pub const MAX_FRAME: usize = 64 * 1024;
/// Default wait for the Mac's verdict: strictly shorter than the 10 s
/// `PreToolUse` hook timeout in `plugins/waylode/hooks/hooks.json` so a timed-out
/// remote deny is emitted before Claude Code fails open (spec 004 T-38).
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(8);
/// Upper bound on a configured deadline; a larger value is clamped.
pub const MAX_DEADLINE: Duration = Duration::from_secs(600);
/// Domain separator prefixed to every signed verdict.
pub const SIGNING_DOMAIN: &[u8] = b"waylode-gate-verdict-v1\0";

const SESSION_ID_MAX: usize = 256;
const HEX32_LEN: usize = 64;

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// A frame could not be read, written or decoded.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The declared or supplied body exceeds [`MAX_FRAME`].
    Oversize(usize),
    /// The stream ended inside a header or body.
    Truncated,
    /// The stream ended cleanly before any frame byte.
    Closed,
    /// The underlying reader or writer failed.
    Io(String),
    /// The body is not valid UTF-8.
    Utf8,
    /// The body is not valid JSON of the expected shape.
    Json(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversize(n) => write!(f, "oversize frame ({n} bytes, limit {MAX_FRAME})"),
            Self::Truncated => f.write_str("truncated frame"),
            Self::Closed => f.write_str("channel closed before a frame arrived"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Utf8 => f.write_str("frame body is not valid UTF-8"),
            Self::Json(e) => write!(f, "frame body is not valid JSON: {e}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Fills `buf` from `r`, returning how many bytes arrived before EOF.
fn fill<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize, FrameError> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e.to_string())),
        }
    }
    Ok(got)
}

/// Reads one frame body. Oversize is rejected from the header alone.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Vec<u8>, FrameError> {
    let mut header = [0u8; 4];
    match fill(r, &mut header)? {
        0 => return Err(FrameError::Closed),
        4 => {}
        _ => return Err(FrameError::Truncated),
    }
    let declared = u32::from_be_bytes(header) as usize;
    if declared > MAX_FRAME {
        return Err(FrameError::Oversize(declared));
    }
    let mut body = vec![0u8; declared];
    if fill(r, &mut body)? < declared {
        return Err(FrameError::Truncated);
    }
    Ok(body)
}

/// Writes one frame.
pub fn write_frame<W: Write>(w: &mut W, body: &[u8]) -> Result<(), FrameError> {
    if body.len() > MAX_FRAME {
        return Err(FrameError::Oversize(body.len()));
    }
    let len = u32::try_from(body.len()).map_err(|_| FrameError::Oversize(body.len()))?;
    w.write_all(&len.to_be_bytes())
        .and_then(|()| w.write_all(body))
        .and_then(|()| w.flush())
        .map_err(|e| FrameError::Io(e.to_string()))
}

/// Serializes `value` as JSON and writes it as one frame.
pub fn write_json_frame<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    let body = serde_json::to_vec(value).map_err(|e| FrameError::Json(e.to_string()))?;
    write_frame(w, &body)
}

/// Decodes a frame body: UTF-8 first, then JSON, with unknown fields refused.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    let text = std::str::from_utf8(body).map_err(|_| FrameError::Utf8)?;
    serde_json::from_str(text).map_err(|e| FrameError::Json(e.to_string()))
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

fn is_hex32(s: &str) -> bool {
    s.len() == HEX32_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Computes lowercase hex SHA-256 over raw hook input bytes.
#[must_use]
pub fn sha256_hex(input: &[u8]) -> String {
    hex::encode(Sha256::digest(input))
}

/// Raw hook metadata supplied by the remote hook caller before the proxy mints
/// a fresh random nonce and computes `input_sha256` locally (spec 004 T-22).
///
/// Deliberately carries no `nonce` or `input_sha256` fields (`deny_unknown_fields`
/// rejects them) so a caller cannot replay a previously signed `no_opinion`
/// request/verdict pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawHookRequest {
    pub session_id: String,
    pub tool: String,
    pub cwd: String,
    /// Raw hook tool input payload; hashed locally by the proxy into `input_sha256`.
    #[serde(default)]
    pub raw_input: String,
}

impl RawHookRequest {
    /// Mints a [`GateRequest`] with a fresh random nonce and locally computed
    /// `input_sha256` from `raw_input`.
    pub fn into_gate_request(&self) -> Result<GateRequest, String> {
        GateRequest::from_raw(
            &self.session_id,
            &self.tool,
            &self.cwd,
            self.raw_input.as_bytes(),
        )
    }
}

/// What the remote hook asks the Mac to judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRequest {
    pub session_id: String,
    /// 32 random bytes, lowercase hex. Fresh per request; binds a verdict to it.
    pub nonce: String,
    pub tool: String,
    pub cwd: String,
    /// Lowercase hex SHA-256 of the canonical tool input.
    pub input_sha256: String,
}

impl GateRequest {
    /// Builds a request with a fresh random nonce and locally computed
    /// `input_sha256` from `raw_input`.
    pub fn from_raw(
        session_id: &str,
        tool: &str,
        cwd: &str,
        raw_input: &[u8],
    ) -> Result<Self, String> {
        let digest = sha256_hex(raw_input);
        Self::new(session_id, tool, cwd, &digest)
    }

    /// Builds a request with a fresh random nonce.
    pub fn new(
        session_id: &str,
        tool: &str,
        cwd: &str,
        input_sha256: &str,
    ) -> Result<Self, String> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| format!("no entropy for nonce: {e}"))?;
        let req = Self {
            session_id: session_id.to_owned(),
            nonce: hex::encode(raw),
            tool: tool.to_owned(),
            cwd: cwd.to_owned(),
            input_sha256: input_sha256.to_owned(),
        };
        req.validate()?;
        Ok(req)
    }

    /// Shape check applied before a request is trusted for verification.
    pub fn validate(&self) -> Result<(), String> {
        if self.session_id.is_empty() || self.session_id.len() > SESSION_ID_MAX {
            return Err("session_id must be 1..=256 bytes".to_owned());
        }
        if !is_hex32(&self.nonce) {
            return Err("nonce must be 64 lowercase hex characters".to_owned());
        }
        if !is_hex32(&self.input_sha256) {
            return Err("input_sha256 must be 64 lowercase hex characters".to_owned());
        }
        if self.tool.is_empty() {
            return Err("tool must not be empty".to_owned());
        }
        Ok(())
    }
}

/// The Mac's possible opinions. There is deliberately no `allow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Deny,
    Ask,
    NoOpinion,
}

impl Decision {
    const fn tag(self) -> u8 {
        match self {
            Self::Deny => 1,
            Self::Ask => 2,
            Self::NoOpinion => 3,
        }
    }
}

/// The Mac's signed answer to one [`GateRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub session_id: String,
    pub nonce: String,
    pub input_sha256: String,
    pub decision: Decision,
    pub reason: String,
    /// Hex Ed25519 signature over [`Verdict::signing_bytes`]. Absent means unsigned.
    #[serde(default)]
    pub sig: String,
}

fn put_field(out: &mut Vec<u8>, field: &str) {
    let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field.as_bytes());
}

impl Verdict {
    /// The exact bytes the Mac signs; see the module docs for the layout.
    #[must_use]
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            SIGNING_DOMAIN.len()
                + 17
                + self.session_id.len()
                + self.nonce.len()
                + self.input_sha256.len()
                + self.reason.len(),
        );
        out.extend_from_slice(SIGNING_DOMAIN);
        put_field(&mut out, &self.session_id);
        put_field(&mut out, &self.nonce);
        put_field(&mut out, &self.input_sha256);
        out.push(self.decision.tag());
        put_field(&mut out, &self.reason);
        out
    }
}

// ---------------------------------------------------------------------------
// Outcome and verification
// ---------------------------------------------------------------------------

/// What the host should do. There is no allow variant, by design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Refuse the tool call.
    Deny { reason: String },
    /// Ask the human.
    Ask { reason: String },
    /// Verified no-opinion: the host's own permission rules decide.
    NoDecision,
}

fn deny(reason: impl Into<String>) -> Outcome {
    Outcome::Deny {
        reason: reason.into(),
    }
}

/// Parses a 64-hex-character Ed25519 public key.
pub fn parse_public_key_hex(s: &str) -> Result<VerifyingKey, String> {
    let raw = hex::decode(s.trim()).map_err(|_| "Mac public key is not valid hex".to_owned())?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| "Mac public key must be 32 bytes".to_owned())?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| "Mac public key is not a valid point".to_owned())
}

/// Accepts the verdict only if it is signed by the pinned key and bound to this
/// exact request (session, nonce, input hash). Anything else denies.
#[must_use]
pub fn verify(request: &GateRequest, verdict: &Verdict, mac_public_key: &VerifyingKey) -> Outcome {
    if let Err(e) = request.validate() {
        return deny(format!("invalid gate request: {e}"));
    }
    if verdict.sig.is_empty() {
        return deny("unsigned verdict");
    }
    if verdict.session_id != request.session_id {
        return deny("verdict session_id does not match the request");
    }
    if verdict.nonce != request.nonce {
        return deny("verdict nonce does not match the request (replay)");
    }
    if verdict.input_sha256 != request.input_sha256 {
        return deny("verdict input hash does not match the request");
    }
    let Ok(sig_raw) = hex::decode(&verdict.sig) else {
        return deny("malformed signature encoding");
    };
    let Ok(sig_bytes) = <[u8; 64]>::try_from(sig_raw.as_slice()) else {
        return deny("malformed signature length");
    };
    if mac_public_key
        .verify_strict(&verdict.signing_bytes(), &Signature::from_bytes(&sig_bytes))
        .is_err()
    {
        return deny("signature does not verify against the pinned Mac key");
    }
    match verdict.decision {
        Decision::Deny => deny(if verdict.reason.is_empty() {
            "denied by the Mac".to_owned()
        } else {
            verdict.reason.clone()
        }),
        Decision::Ask => Outcome::Ask {
            reason: verdict.reason.clone(),
        },
        Decision::NoOpinion => Outcome::NoDecision,
    }
}

// ---------------------------------------------------------------------------
// Deadline-bounded relay
// ---------------------------------------------------------------------------

type FrameResult = Result<Vec<u8>, FrameError>;

/// Reads up to `count` frames on a worker thread so the caller can enforce a
/// deadline over a blocking reader. The worker stops at the first error.
fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    count: usize,
) -> Result<mpsc::Receiver<FrameResult>, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("gate-proxy-reader".to_owned())
        .spawn(move || {
            for _ in 0..count {
                let frame = read_frame(&mut reader);
                let failed = frame.is_err();
                if tx.send(frame).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|e| format!("could not start verdict reader: {e}"))?;
    Ok(rx)
}

fn next_frame(rx: &mpsc::Receiver<FrameResult>, deadline_at: Instant) -> Result<Vec<u8>, Outcome> {
    let wait = deadline_at.saturating_duration_since(Instant::now());
    match rx.recv_timeout(wait) {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(e)) => Err(deny(format!("bad frame from the Mac: {e}"))),
        Err(RecvTimeoutError::Timeout) => Err(deny(
            "no verdict from the Mac before the deadline (Mac unreachable)",
        )),
        Err(RecvTimeoutError::Disconnected) => Err(deny("verdict channel ended without a verdict")),
    }
}

fn deadline_instant(deadline: Duration) -> Instant {
    Instant::now() + deadline.min(MAX_DEADLINE)
}

fn verify_body(request: &GateRequest, body: &[u8], key: &VerifyingKey) -> Outcome {
    match decode_body::<Verdict>(body) {
        Ok(verdict) => verify(request, &verdict, key),
        Err(e) => deny(format!("malformed verdict: {e}")),
    }
}

/// Waits up to `deadline` for one verdict frame on `reader` and verifies it
/// against `request`. Any failure to obtain a verified answer is a deny.
#[must_use]
pub fn decide<R: Read + Send + 'static>(
    request: &GateRequest,
    reader: R,
    mac_public_key: &VerifyingKey,
    deadline: Duration,
) -> Outcome {
    let deadline_at = deadline_instant(deadline);
    let rx = match spawn_reader(reader, 1) {
        Ok(rx) => rx,
        Err(e) => return deny(e),
    };
    match next_frame(&rx, deadline_at) {
        Ok(body) => verify_body(request, &body, mac_public_key),
        Err(denied) => denied,
    }
}

/// Relay form used by the binary (spec 004 T-22): mints a fresh random nonce
/// and hashes `raw.raw_input` locally via [`GateRequest::from_raw`], emits the
/// [`GateRequest`] frame on `writer` so the Mac can sign a verdict bound to
/// that fresh nonce, then waits up to `deadline` for the signed [`Verdict`]
/// frame on `reader` and verifies it. Any failure is a deny.
#[must_use]
pub fn decide_relay<R: Read + Send + 'static, W: Write>(
    raw: &RawHookRequest,
    writer: &mut W,
    reader: R,
    mac_public_key: &VerifyingKey,
    deadline: Duration,
) -> Outcome {
    let request = match raw.into_gate_request() {
        Ok(req) => req,
        Err(e) => return deny(format!("invalid gate request: {e}")),
    };
    if let Err(e) = write_json_frame(writer, &request) {
        return deny(format!("failed to send gate request to the Mac: {e}"));
    }
    decide(&request, reader, mac_public_key, deadline)
}

/// Stream form used for testing or pre-framed readers: frame 1 is the hook's
/// [`GateRequest`], frame 2 is the Mac's [`Verdict`]. `deadline` bounds both
/// together.
#[must_use]
pub fn decide_stream<R: Read + Send + 'static>(
    reader: R,
    mac_public_key: &VerifyingKey,
    deadline: Duration,
) -> Outcome {
    let deadline_at = deadline_instant(deadline);
    let rx = match spawn_reader(reader, 2) {
        Ok(rx) => rx,
        Err(e) => return deny(e),
    };
    let request = match next_frame(&rx, deadline_at) {
        Ok(body) => match decode_body::<GateRequest>(&body) {
            Ok(request) => request,
            Err(e) => return deny(format!("malformed gate request: {e}")),
        },
        Err(denied) => return denied,
    };
    match next_frame(&rx, deadline_at) {
        Ok(body) => verify_body(&request, &body, mac_public_key),
        Err(denied) => denied,
    }
}
