//! Shared Rust client transport for the DevCouncil unified versioned framed
//! stdio RPC protocol (`dc-stdio-rpc/1`).
//!
//! Wire contract: `DevCouncil/protocols/stdio-rpc/v1.schema.json`
//!
//! Every frame on stdin/stdout has the form:
//!
//! ```text
//! DC-RPC/<version> <KIND>\n
//! <byte_length>\n
//! <exact byte_length bytes of UTF-8 JSON>
//! ```
//!
//! Sessions begin with a mandatory `HELLO` -> `READY` version handshake.
//! If the requested protocol version is unsupported, the server replies with a
//! structured `ERR` frame (`code = "unsupported_version"`) carrying its
//! supported version range and closes the stream.
//!
//! Properties preserved at the process boundary:
//! - Bounded header and payload reads (refuses oversized headers/frames).
//! - Background stderr drain capped at `MAX_STDERR_BYTES` so child processes
//!   cannot deadlock on a full stderr pipe.
//! - Secret-safe, single-line error reporting.

use std::fmt;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::procguard::{self, Ownership, Registration};

/// Canonical protocol identifier advertised during handshake.
pub const PROTOCOL_NAME: &str = "dc-stdio-rpc";

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Frame magic prefix.
pub const FRAME_MAGIC: &str = "DC-RPC";

/// Maximum length of a frame header line or byte-length line.
pub const MAX_HEADER_BYTES: usize = 128;

/// Maximum JSON payload size for a single frame (64 MiB).
pub const MAX_FRAME_BYTES: usize = 64 << 20;

/// Maximum bytes retained from a child's stderr for diagnostics.
pub const MAX_STDERR_BYTES: usize = 64 << 10;

/// Wire frame kinds defined by `dc-stdio-rpc/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Hello,
    Ready,
    Req,
    Ok,
    Err,
}

impl FrameKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FrameKind::Hello => "HELLO",
            FrameKind::Ready => "READY",
            FrameKind::Req => "REQ",
            FrameKind::Ok => "OK",
            FrameKind::Err => "ERR",
        }
    }

    pub fn parse(s: &str) -> Result<Self, RpcError> {
        match s {
            "HELLO" => Ok(FrameKind::Hello),
            "READY" => Ok(FrameKind::Ready),
            "REQ" => Ok(FrameKind::Req),
            "OK" => Ok(FrameKind::Ok),
            "ERR" => Ok(FrameKind::Err),
            other => Err(RpcError::Protocol(format!("unknown frame kind {other:?}"))),
        }
    }
}

/// Decoded raw frame from the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub version: u32,
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

/// Metadata returned by the component in its `READY` handshake frame.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReadyInfo {
    pub protocol: String,
    pub version: u32,
    pub component: String,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub max_frame_bytes: Option<usize>,
}

/// Structured error returned by the unified stdio RPC client.
#[derive(Debug)]
pub enum RpcError {
    /// Underlying OS I/O error.
    Io(io::Error),
    /// Wire framing or protocol invariant violation.
    Protocol(String),
    /// Child process exited unexpectedly or transport broke.
    Transport(String),
    /// Server rejected the requested protocol version during `HELLO`.
    VersionMismatch {
        requested: u32,
        supported: Vec<u32>,
        message: String,
    },
    /// Structured remote error returned in an `ERR` frame.
    Remote {
        code: String,
        message: String,
        exit_code: i32,
        retryable: bool,
        details: Option<Value>,
    },
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcError::Io(e) => write!(f, "stdio-rpc io error: {e}"),
            RpcError::Protocol(msg) => write!(f, "stdio-rpc protocol error: {msg}"),
            RpcError::Transport(msg) => write!(f, "stdio-rpc transport error: {msg}"),
            RpcError::VersionMismatch {
                requested,
                supported,
                message,
            } => write!(
                f,
                "stdio-rpc unsupported version {requested} (supported: {supported:?}): {message}"
            ),
            RpcError::Remote { code, message, .. } => {
                write!(f, "stdio-rpc remote error [{code}]: {message}")
            }
        }
    }
}

impl std::error::Error for RpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RpcError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for RpcError {
    fn from(err: io::Error) -> Self {
        RpcError::Io(err)
    }
}

#[derive(Serialize)]
struct HelloPayload<'a> {
    protocol: &'a str,
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    client: Option<&'a str>,
}

#[derive(Serialize)]
struct RequestPayload<'a> {
    id: u64,
    method: &'a str,
    args: &'a [&'a str],
    #[serde(skip_serializing_if = "Option::is_none")]
    stdin_b64: Option<String>,
}

#[derive(Deserialize)]
struct OkEnvelope {
    id: u64,
    ok: bool,
    result: Value,
}

#[derive(Deserialize)]
struct ErrEnvelope {
    #[allow(dead_code)]
    #[serde(default)]
    id: Option<u64>,
    #[allow(dead_code)]
    #[serde(default)]
    ok: bool,
    error: ErrDetail,
}

#[derive(Deserialize)]
struct ErrDetail {
    code: String,
    message: String,
    #[serde(default)]
    exit_code: i32,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    details: Option<Value>,
}

/// Writes one `DC-RPC/<version> <KIND>\n<len>\n<payload>` frame and flushes.
pub fn write_frame<W: Write>(
    writer: &mut W,
    version: u32,
    kind: FrameKind,
    payload: &[u8],
) -> Result<(), RpcError> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(RpcError::Protocol(format!(
            "outbound payload {} bytes exceeds max {}",
            payload.len(),
            MAX_FRAME_BYTES
        )));
    }
    write!(
        writer,
        "{FRAME_MAGIC}/{version} {}\n{}\n",
        kind.as_str(),
        payload.len()
    )?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

/// Reads one bounded `DC-RPC/<version> <KIND>\n<len>\n<payload>` frame.
pub fn read_frame<R: BufRead>(reader: &mut R) -> Result<Frame, RpcError> {
    let header_line = read_bounded_line(reader, MAX_HEADER_BYTES)?;
    let (version, kind) = parse_header_line(&header_line)?;

    let len_line = read_bounded_line(reader, MAX_HEADER_BYTES)?;
    let payload_len: usize = len_line
        .parse()
        .map_err(|_| RpcError::Protocol(format!("invalid frame length {len_line:?}")))?;
    if payload_len > MAX_FRAME_BYTES {
        return Err(RpcError::Protocol(format!(
            "frame payload {payload_len} bytes exceeds max {MAX_FRAME_BYTES}"
        )));
    }

    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload)?;
    Ok(Frame {
        version,
        kind,
        payload,
    })
}

fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> Result<String, RpcError> {
    let mut buf = Vec::with_capacity(64);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(RpcError::Transport(
                "unexpected EOF while reading frame header".to_string(),
            ));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > limit {
                return Err(RpcError::Protocol(format!(
                    "header line exceeds {limit} bytes"
                )));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len() + available.len() > limit {
            return Err(RpcError::Protocol(format!(
                "header line exceeds {limit} bytes"
            )));
        }
        buf.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf)
        .map_err(|_| RpcError::Protocol("frame header is not valid UTF-8".to_string()))
}

fn parse_header_line(line: &str) -> Result<(u32, FrameKind), RpcError> {
    let (prefix, kind_str) = line
        .split_once(' ')
        .ok_or_else(|| RpcError::Protocol(format!("malformed frame header {line:?}")))?;
    let ver_str = prefix
        .strip_prefix(&format!("{FRAME_MAGIC}/"))
        .ok_or_else(|| RpcError::Protocol(format!("unexpected frame magic in {line:?}")))?;
    let version: u32 = ver_str
        .parse()
        .map_err(|_| RpcError::Protocol(format!("invalid protocol version {ver_str:?}")))?;
    let kind = FrameKind::parse(kind_str)?;
    Ok((version, kind))
}

fn decode_err_frame(payload: &[u8], requested_version: Option<u32>) -> RpcError {
    let env: ErrEnvelope = match serde_json::from_slice(payload) {
        Ok(e) => e,
        Err(e) => {
            return RpcError::Protocol(format!(
                "malformed ERR payload: {}",
                sanitize_error_text(&e.to_string())
            ));
        }
    };
    let clean_code = sanitize_error_text(&env.error.code);
    let clean_msg = sanitize_error_text(&env.error.message);
    if clean_code == "unsupported_version" {
        let supported = env
            .error
            .details
            .as_ref()
            .and_then(|d| d.get("supported_versions"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().map(|n| n as u32))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let requested = env
            .error
            .details
            .as_ref()
            .and_then(|d| d.get("requested_version"))
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .or(requested_version)
            .unwrap_or(0);
        return RpcError::VersionMismatch {
            requested,
            supported,
            message: clean_msg,
        };
    }
    RpcError::Remote {
        code: clean_code,
        message: clean_msg,
        exit_code: env.error.exit_code,
        retryable: env.error.retryable,
        details: env.error.details,
    }
}

/// Sanitizes error text so secrets and multiline dumps do not leak across
/// transport boundaries.
pub fn sanitize_error_text(raw: &str) -> String {
    let collapsed = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>();
    let mut sanitized = collapsed.trim().to_string();
    // Redact every occurrence of common bearer/token/secret prefixes.
    for marker in [
        "Bearer ",
        "bearer ",
        "ghp_",
        "gho_",
        "github_pat_",
        "sk-",
        "AKIA",
    ] {
        let mut search_from = 0;
        while let Some(rel_idx) = sanitized[search_from..].find(marker) {
            let idx = search_from + rel_idx;
            let prefix = &sanitized[..idx];
            let tail = &sanitized[idx + marker.len()..];
            let end = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
                .unwrap_or(tail.len());
            let next_search = prefix.len() + "[REDACTED]".len();
            sanitized = format!("{prefix}[REDACTED]{}", &tail[end..]);
            search_from = next_search;
        }
    }
    const MAX_ERR_LEN: usize = 512;
    if sanitized.len() > MAX_ERR_LEN {
        let mut end = MAX_ERR_LEN;
        while !sanitized.is_char_boundary(end) {
            end -= 1;
        }
        sanitized.truncate(end);
        sanitized.push_str("...");
    }
    sanitized
}

/// Minimal RFC 4648 standard base64 encoder (no external crate required).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Persistent stdio RPC client speaking `dc-stdio-rpc/1` to a DevCouncil
/// component (`devmap`, `dcstore`, `dcverify`, or `dcgrep`).
pub struct StdioRpcClient {
    child: Child,
    registration: Registration,
    writer: BufWriter<ChildStdin>,
    reader: BufReader<ChildStdout>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Option<JoinHandle<()>>,
    ready: ReadyInfo,
    next_id: u64,
    closed: bool,
}

impl StdioRpcClient {
    /// Spawns a component binary (e.g., `devmap serve-rpc`) and performs the
    /// mandatory `DC-RPC/1` `HELLO` -> `READY` handshake.
    pub fn spawn(
        program: impl AsRef<Path>,
        args: &[&str],
        client_name: Option<&str>,
    ) -> Result<Self, RpcError> {
        Self::spawn_with_version(program, args, client_name, PROTOCOL_VERSION)
    }

    /// Spawns a component binary and initiates handshake with an explicit
    /// protocol version.
    pub fn spawn_with_version(
        program: impl AsRef<Path>,
        args: &[&str],
        client_name: Option<&str>,
        version: u32,
    ) -> Result<Self, RpcError> {
        let mut cmd = Command::new(program.as_ref());
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let (mut child, registration) = procguard::spawn(&mut cmd, "stdio-rpc", Ownership::Owned)?;

        let Some(stdin) = child.stdin.take() else {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(RpcError::Transport(
                "failed to acquire child stdin".to_string(),
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(RpcError::Transport(
                "failed to acquire child stdout".to_string(),
            ));
        };
        let stderr = child.stderr.take();

        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_thread = stderr.map(|mut pipe| {
            let buf = Arc::clone(&stderr_buf);
            thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = buf.lock() {
                                let remaining = MAX_STDERR_BYTES.saturating_sub(guard.len());
                                if remaining > 0 {
                                    let take = remaining.min(n);
                                    guard.extend_from_slice(&chunk[..take]);
                                }
                            }
                        }
                    }
                }
            })
        });

        let mut writer = BufWriter::new(stdin);
        let mut reader = BufReader::new(stdout);

        let hello_bytes = serde_json::to_vec(&HelloPayload {
            protocol: PROTOCOL_NAME,
            version,
            client: client_name,
        })
        .map_err(|e| RpcError::Protocol(format!("serialize HELLO: {e}")))?;

        if let Err(err) = write_frame(&mut writer, version, FrameKind::Hello, &hello_bytes) {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            if let Some(handle) = stderr_thread {
                let _ = handle.join();
            }
            return Err(err);
        }

        let reply = match read_frame(&mut reader) {
            Ok(frame) => frame,
            Err(err) => {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let stderr_note = stderr_summary(&stderr_buf);
                return Err(attach_stderr(err, &stderr_note));
            }
        };

        match reply.kind {
            FrameKind::Ready => {
                let ready: ReadyInfo = match serde_json::from_slice(&reply.payload) {
                    Ok(info) => info,
                    Err(e) => {
                        let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                        if let Some(handle) = stderr_thread {
                            let _ = handle.join();
                        }
                        return Err(RpcError::Protocol(format!(
                            "malformed READY payload: {}",
                            sanitize_error_text(&e.to_string())
                        )));
                    }
                };
                if ready.protocol != PROTOCOL_NAME || ready.version != version {
                    let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                    if let Some(handle) = stderr_thread {
                        let _ = handle.join();
                    }
                    return Err(RpcError::Protocol(format!(
                        "unexpected protocol {:?} version {} (want {:?} version {})",
                        ready.protocol, ready.version, PROTOCOL_NAME, version
                    )));
                }
                Ok(Self {
                    child,
                    registration,
                    writer,
                    reader,
                    stderr_buf,
                    stderr_thread,
                    ready,
                    next_id: 1,
                    closed: false,
                })
            }
            FrameKind::Err => {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                Err(decode_err_frame(&reply.payload, Some(version)))
            }
            other => {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                Err(RpcError::Protocol(format!(
                    "expected READY or ERR during handshake, got {}",
                    other.as_str()
                )))
            }
        }
    }

    /// Returns the component metadata negotiated during `HELLO`/`READY`.
    pub fn ready(&self) -> &ReadyInfo {
        &self.ready
    }

    /// Invokes a component method with CLI-style arguments and returns its JSON
    /// result payload.
    pub fn call(&mut self, method: &str, args: &[&str]) -> Result<Value, RpcError> {
        self.call_with_stdin(method, args, None)
    }

    /// Invokes a component method with optional raw stdin bytes (base64-encoded
    /// in the request envelope).
    pub fn call_with_stdin(
        &mut self,
        method: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
    ) -> Result<Value, RpcError> {
        if self.closed {
            return Err(RpcError::Transport("client is already closed".to_string()));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);

        let payload = serde_json::to_vec(&RequestPayload {
            id,
            method,
            args,
            stdin_b64: stdin_bytes.map(encode_base64),
        })
        .map_err(|e| RpcError::Protocol(format!("serialize REQ: {e}")))?;

        write_frame(
            &mut self.writer,
            self.ready.version,
            FrameKind::Req,
            &payload,
        )?;

        let frame = match read_frame(&mut self.reader) {
            Ok(f) => f,
            Err(err) => {
                let note = stderr_summary(&self.stderr_buf);
                return Err(attach_stderr(err, &note));
            }
        };

        match frame.kind {
            FrameKind::Ok => {
                let env: OkEnvelope = serde_json::from_slice(&frame.payload).map_err(|e| {
                    RpcError::Protocol(format!(
                        "malformed OK payload: {}",
                        sanitize_error_text(&e.to_string())
                    ))
                })?;
                if env.id != id {
                    return Err(RpcError::Protocol(format!(
                        "response id {} does not match request id {}",
                        env.id, id
                    )));
                }
                if !env.ok {
                    return Err(RpcError::Protocol("OK frame carried ok=false".to_string()));
                }
                Ok(env.result)
            }
            FrameKind::Err => Err(decode_err_frame(&frame.payload, None)),
            other => Err(RpcError::Protocol(format!(
                "expected OK or ERR reply, got {}",
                other.as_str()
            ))),
        }
    }

    /// Gracefully closes the session by flushing stdin and waiting for the
    /// child to exit.
    pub fn close(mut self) -> Result<(), RpcError> {
        self.shutdown_inner();
        Ok(())
    }

    fn shutdown_inner(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.writer.flush();
        let _ = self
            .registration
            .stop_and_reap(&mut self.child, Duration::ZERO);
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StdioRpcClient {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn stderr_summary(buf: &Arc<Mutex<Vec<u8>>>) -> String {
    let guard = match buf.lock() {
        Ok(g) => g,
        Err(_) => return String::new(),
    };
    if guard.is_empty() {
        return String::new();
    }
    sanitize_error_text(&String::from_utf8_lossy(&guard))
}

fn attach_stderr(err: RpcError, note: &str) -> RpcError {
    if note.is_empty() {
        return err;
    }
    match err {
        RpcError::Transport(msg) => RpcError::Transport(format!("{msg} (stderr: {note})")),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_round_trip_all_kinds() {
        for kind in [
            FrameKind::Hello,
            FrameKind::Ready,
            FrameKind::Req,
            FrameKind::Ok,
            FrameKind::Err,
        ] {
            let payload = br#"{"hello":"world"}"#;
            let mut wire = Vec::new();
            write_frame(&mut wire, PROTOCOL_VERSION, kind, payload).unwrap();

            let mut cursor = Cursor::new(wire);
            let decoded = read_frame(&mut cursor).unwrap();
            assert_eq!(decoded.version, PROTOCOL_VERSION);
            assert_eq!(decoded.kind, kind);
            assert_eq!(decoded.payload, payload);
        }
    }

    #[test]
    fn read_frame_rejects_oversized_header() {
        let mut wire = vec![b'A'; MAX_HEADER_BYTES + 16];
        wire.push(b'\n');
        let mut cursor = Cursor::new(wire);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(err, RpcError::Protocol(_)));
    }

    #[test]
    fn read_frame_rejects_oversized_payload() {
        let wire = format!("{FRAME_MAGIC}/1 OK\n{}\n", MAX_FRAME_BYTES + 1);
        let mut cursor = Cursor::new(wire.into_bytes());
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(err, RpcError::Protocol(_)));
    }

    #[test]
    fn decode_err_frame_handles_version_mismatch() {
        let payload = br#"{
            "id": null,
            "ok": false,
            "error": {
                "code": "unsupported_version",
                "message": "protocol version 99 is not supported",
                "exit_code": 2,
                "retryable": false,
                "details": {
                    "requested_version": 99,
                    "supported_versions": [1]
                }
            }
        }"#;
        match decode_err_frame(payload, Some(99)) {
            RpcError::VersionMismatch {
                requested,
                supported,
                message,
            } => {
                assert_eq!(requested, 99);
                assert_eq!(supported, vec![1]);
                assert!(message.contains("not supported"));
            }
            other => panic!("expected VersionMismatch, got {other:?}"),
        }
    }

    #[test]
    fn sanitize_error_text_redacts_secrets_and_collapses_newlines() {
        let raw = "auth failed:\nAuthorization: Bearer secret-token-123\nghp_abcdefghijkl";
        let clean = sanitize_error_text(raw);
        assert!(!clean.contains('\n'));
        assert!(!clean.contains("secret-token-123"));
        assert!(!clean.contains("ghp_abcdefghijkl"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn sanitize_error_text_redacts_multiple_occurrences_of_same_prefix() {
        let tok_a = format!("ghp_{}", "A".repeat(36));
        let tok_b = format!("ghp_{}", "B".repeat(36));
        let raw = format!("first={tok_a} second={tok_b} third=Bearer alpha Bearer beta");
        let clean = sanitize_error_text(&raw);
        assert!(!clean.contains(&tok_a));
        assert!(!clean.contains(&tok_b));
        assert!(!clean.contains("alpha"));
        assert!(!clean.contains("beta"));
        assert_eq!(clean.matches("[REDACTED]").count(), 4);
    }

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[cfg(unix)]
    #[test]
    fn live_client_handshake_call_and_version_mismatch() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("gitpulse-stdio-rpc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script_path = dir.join("mock-rpc.sh");
        let script = r#"#!/bin/sh
IFS= read -r header || exit 0
IFS= read -r length || exit 0
dd bs=1 count="$length" 2>/dev/null >/dev/null
case "$header" in
  "DC-RPC/1 HELLO")
    ready='{"protocol":"dc-stdio-rpc","version":1,"component":"mock","methods":["ping"]}'
    printf 'DC-RPC/1 READY\n%d\n%s' "${#ready}" "$ready"
    ;;
  *)
    err='{"id":null,"ok":false,"error":{"code":"unsupported_version","message":"unsupported protocol version","exit_code":2,"retryable":false,"details":{"requested_version":99,"supported_versions":[1]}}}'
    printf 'DC-RPC/1 ERR\n%d\n%s' "${#err}" "$err"
    exit 0
    ;;
esac
while IFS= read -r req_header; do
  IFS= read -r req_len || break
  dd bs=1 count="$req_len" 2>/dev/null >/dev/null
  reply='{"id":1,"ok":true,"result":{"pong":true}}'
  printf 'DC-RPC/1 OK\n%d\n%s' "${#reply}" "$reply"
done
"#;
        std::fs::write(&script_path, script).unwrap();
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();

        // 1. Happy path handshake + call
        let mut client = StdioRpcClient::spawn(&script_path, &[], Some("gitpulse-test")).unwrap();
        assert_eq!(client.ready().component, "mock");
        assert_eq!(client.ready().version, 1);
        let result = client.call("ping", &[]).unwrap();
        assert_eq!(result["pong"], serde_json::json!(true));
        client.close().unwrap();

        // 2. Version mismatch negotiation error
        let err = StdioRpcClient::spawn_with_version(&script_path, &[], Some("gitpulse-test"), 99)
            .err()
            .expect("expected version mismatch");
        match err {
            RpcError::VersionMismatch {
                requested,
                supported,
                ..
            } => {
                assert_eq!(requested, 99);
                assert_eq!(supported, vec![1]);
            }
            other => panic!("expected VersionMismatch, got {other:?}"),
        }

        // 3. READY frame advertising a mismatched protocol version is rejected
        let mismatch_script_path = dir.join("mock-rpc-ready-mismatch.sh");
        let mismatch_script = r#"#!/bin/sh
IFS= read -r header || exit 0
IFS= read -r length || exit 0
dd bs=1 count="$length" 2>/dev/null >/dev/null
ready='{"protocol":"dc-stdio-rpc","version":2,"component":"mock","methods":["ping"]}'
printf 'DC-RPC/1 READY\n%d\n%s' "${#ready}" "$ready"
"#;
        std::fs::write(&mismatch_script_path, mismatch_script).unwrap();
        let mut perms = std::fs::metadata(&mismatch_script_path)
            .unwrap()
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mismatch_script_path, perms).unwrap();

        let err = StdioRpcClient::spawn(&mismatch_script_path, &[], Some("gitpulse-test"))
            .err()
            .expect("expected protocol error for mismatched READY version");
        match err {
            RpcError::Protocol(msg) => {
                assert!(msg.contains("version 2"), "unexpected error: {msg}");
                assert!(msg.contains("version 1"), "unexpected error: {msg}");
            }
            other => panic!("expected Protocol error, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
