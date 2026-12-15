//! Isolated Stage 1 GPUI terminal spike foundation.
//!
//! This crate intentionally lives in its own Cargo workspace under
//! `experiments/gpui-terminal/` so Stage 1 terminal experiments link
//! `waylode-vt` by local path and talk to `waylode-ptyd` over its existing
//! Unix-domain socket framing protocol without pulling any GPUI dependency
//! into `src-tauri/Cargo.toml` or `src-tauri/Cargo.lock`.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use waylode_vt::VtCore;

/// Protocol revision spoken by `waylode-ptyd` (`src-tauri/src/terminal/host/proto.rs`).
pub const PTYD_PROTOCOL: u32 = 6;

/// Upper bound on a JSON header frame accepted from `waylode-ptyd` (512 KiB).
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Upper bound on a raw binary payload frame accepted from `waylode-ptyd` (64 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Subset of `waylode-ptyd` client requests needed by a Stage 1 terminal spike.
///
/// Mirrors the wire schema in `src-tauri/src/terminal/host/proto.rs` without
/// depending on `waylode_lib` (which carries Tauri and desktop dependencies).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PtydRequest {
    /// Frozen protocol handshake; answered with a `hello` reply.
    Hello { protocol: u32, build: String },
    /// List active sessions held by `waylode-ptyd`.
    List,
    /// Attach to an existing session at the given grid geometry.
    Attach {
        session: String,
        rows: u16,
        cols: u16,
    },
    /// Send raw keystroke bytes (carried in the frame payload) to `session`.
    Write { session: String },
    /// Resize an attached session's PTY geometry.
    Resize {
        session: String,
        rows: u16,
        cols: u16,
    },
    /// Acknowledge rendered output bytes to replenish `waylode-ptyd`'s flow window.
    Ack { session: String, bytes: usize },
    /// Detach the terminal view from `session` without killing the PTY.
    Detach { session: String },
}

/// Request envelope carrying a correlation `id` alongside the flattened `op`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: PtydRequest,
}

/// A single decoded `waylode-ptyd` wire frame (JSON header + raw byte payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireFrame {
    pub header: serde_json::Value,
    pub payload: Vec<u8>,
}

/// Writes one length-prefixed `waylode-ptyd` frame:
/// `[4-byte BE header len][JSON header][4-byte BE payload len][raw payload]`.
///
/// Enforcing the same bounds as `waylode-ptyd` keeps spike clients from
/// triggering abrupt socket disconnects on oversized writes.
pub fn write_frame<W: Write>(
    writer: &mut W,
    header: &impl Serialize,
    payload: &[u8],
) -> io::Result<()> {
    let header_bytes = serde_json::to_vec(header)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if header_bytes.len() > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "header length {} exceeds MAX_HEADER_BYTES ({MAX_HEADER_BYTES})",
                header_bytes.len()
            ),
        ));
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "payload length {} exceeds MAX_PAYLOAD_BYTES ({MAX_PAYLOAD_BYTES})",
                payload.len()
            ),
        ));
    }

    let header_len = u32::try_from(header_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "header length overflow"))?;
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload length overflow"))?;

    writer.write_all(&header_len.to_be_bytes())?;
    writer.write_all(&header_bytes)?;
    writer.write_all(&payload_len.to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Reads one length-prefixed `waylode-ptyd` frame from `reader`.
///
/// Fails closed if either length prefix exceeds the protocol caps so a corrupt
/// peer cannot force unbounded allocation.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<WireFrame> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let header_len = u32::from_be_bytes(len_buf) as usize;
    if header_len > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("header length {header_len} exceeds MAX_HEADER_BYTES ({MAX_HEADER_BYTES})"),
        ));
    }

    let mut header_bytes = vec![0u8; header_len];
    reader.read_exact(&mut header_bytes)?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    reader.read_exact(&mut len_buf)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("payload length {payload_len} exceeds MAX_PAYLOAD_BYTES ({MAX_PAYLOAD_BYTES})"),
        ));
    }

    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload)?;

    Ok(WireFrame { header, payload })
}

/// Bridges raw PTY output bytes from `waylode-ptyd` into Waylode's standalone
/// `waylode_vt::VtCore` state engine.
///
/// Keeping this bridge independent of any GUI toolkit lets Stage 1 benchmark
/// parsing and screen-state extraction separately from GPU rendering.
pub struct TerminalBridge {
    core: VtCore,
}

impl TerminalBridge {
    /// Creates a new bridge with the requested grid dimensions and scrollback.
    pub fn new(rows: usize, cols: usize, scrollback: usize) -> Self {
        Self {
            core: VtCore::new(rows, cols, scrollback),
        }
    }

    /// Feeds raw PTY output bytes into `waylode-vt`.
    pub fn feed_output(&mut self, bytes: &[u8]) {
        self.core.feed(bytes);
    }

    /// Resizes the underlying terminal grid.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.core.resize(rows, cols);
    }

    /// Total bytes handed to `waylode-vt` so far.
    pub fn fed_bytes(&self) -> u64 {
        self.core.fed()
    }

    /// Logical lines currently in scrollback + visible screen.
    pub fn logical_lines(&self) -> Vec<String> {
        self.core.logical_lines()
    }
}

/// Unix-domain socket helper for handshaking with a running `waylode-ptyd`.
#[cfg(unix)]
pub mod unix_client {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::path::Path;

    /// Connects to a `waylode-ptyd` Unix socket and sends the frozen `hello`
    /// handshake, returning the host's reply frame.
    pub fn hello_handshake(socket_path: &Path, build_id: &str) -> io::Result<WireFrame> {
        let mut stream = UnixStream::connect(socket_path)?;
        let req = RequestEnvelope {
            id: 1,
            request: PtydRequest::Hello {
                protocol: PTYD_PROTOCOL,
                build: build_id.to_owned(),
            },
        };
        write_frame(&mut stream, &req, &[])?;
        read_frame(&mut stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_roundtrip_preserves_header_and_raw_payload() {
        let envelope = RequestEnvelope {
            id: 42,
            request: PtydRequest::Write {
                session: "term-1".into(),
            },
        };
        let payload = b"echo hello\r";
        let mut buf = Vec::new();
        write_frame(&mut buf, &envelope, payload).expect("write frame");

        let mut cursor = Cursor::new(buf);
        let decoded = read_frame(&mut cursor).expect("read frame");
        assert_eq!(decoded.header["id"], 42);
        assert_eq!(decoded.header["op"], "write");
        assert_eq!(decoded.header["session"], "term-1");
        assert_eq!(decoded.payload, payload);
    }

    #[test]
    fn write_frame_rejects_oversized_payload() {
        let envelope = RequestEnvelope {
            id: 1,
            request: PtydRequest::List,
        };
        let oversized = vec![b'x'; MAX_PAYLOAD_BYTES + 1];
        let mut buf = Vec::new();
        let err = write_frame(&mut buf, &envelope, &oversized).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn read_frame_rejects_oversized_header_prefix() {
        let bad_len = ((MAX_HEADER_BYTES + 1) as u32).to_be_bytes();
        let mut cursor = Cursor::new(bad_len.to_vec());
        let err = read_frame(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn terminal_bridge_feeds_waylode_vt_and_extracts_lines() {
        let mut bridge = TerminalBridge::new(24, 80, 100);
        bridge.feed_output(b"waylode stage-1\r\nsecond line");
        assert_eq!(bridge.fed_bytes(), 28);
        let lines = bridge.logical_lines();
        assert_eq!(lines[0], "waylode stage-1");
        assert_eq!(lines[1], "second line");
    }
}
