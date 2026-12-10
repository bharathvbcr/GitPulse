//! Wire frames exchanged between Waylode and `waylode-mavid`.
//!
//! Reuses the framed request/reply/event layout and frozen `hello`/`retire`
//! handshake from `docs/TERMINAL_HOST.md`: a 4-byte big-endian header length,
//! that many bytes of JSON, a 4-byte big-endian payload length, and that many
//! raw payload bytes.

use crate::mavi::{MaviAttachmentInput, StartRequest};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Protocol spoken by this build. Bumped whenever a non-frozen frame changes.
pub const PROTOCOL: u32 = 1;

/// Longest JSON header accepted (32 MiB to accommodate full 24 MiB replay rings
/// and turns with inline image attachments).
pub const MAX_HEADER_BYTES: usize = 32 * 1024 * 1024;

/// Longest raw payload accepted.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// App → host. Every request gets exactly one reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request {
    /// Frozen across protocol versions. Answered with [`Hello`].
    Hello {
        protocol: u32,
        build: String,
    },
    /// Frozen across protocol versions. A host with no live sessions and no
    /// connected app exits cleanly. Answered with [`Retired`].
    Retire,
    Start {
        request: StartRequest,
    },
    Send {
        id: String,
        text: String,
        #[serde(default)]
        attachments: Vec<MaviAttachmentInput>,
    },
    Answer {
        id: String,
        request_id: String,
        decision: String,
        #[serde(default)]
        message: Option<String>,
    },
    Interrupt {
        id: String,
    },
    SetMode {
        id: String,
        mode: String,
        #[serde(default)]
        acknowledged: bool,
    },
    Stop {
        id: String,
    },
    StopAll,
    List,
    Events {
        id: String,
        after: u64,
    },
    FileDiff {
        id: String,
        path: String,
    },
}

/// A request paired with the id its reply will carry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// Host → app frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame {
    /// Answer to request `id`: `ok` or `error`, never both.
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Live Mavi event (`mavi-event` or `mavi-status`) emitted by a session.
    Event {
        name: String,
        payload: serde_json::Value,
    },
}

/// Answer to [`Request::Hello`]. Frozen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub build: String,
    pub pid: u32,
    pub sessions: usize,
}

/// Answer to [`Request::Retire`]. Frozen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub retired: bool,
    pub sessions: usize,
}

/// Writes one framed message in a single `write_all` so frames from concurrent
/// threads under one writer lock never interleave.
pub fn write_frame(
    out: &mut impl Write,
    header: &impl Serialize,
    payload: &[u8],
) -> io::Result<()> {
    let header = serde_json::to_vec(header).map_err(io::Error::other)?;
    if header.len() > MAX_HEADER_BYTES || payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a mavi host frame of {} + {} bytes is over its bound",
                header.len(),
                payload.len()
            ),
        ));
    }
    let mut frame = Vec::with_capacity(8 + header.len() + payload.len());
    frame.extend_from_slice(&(header.len() as u32).to_be_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one framed message: its JSON header and raw payload.
/// `Ok(None)` is a clean EOF between frames; EOF inside a frame is an error.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut length = [0u8; 4];
    if !read_exact_or_eof(input, &mut length)? {
        return Ok(None);
    }
    let header_len = u32::from_be_bytes(length) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(oversized("header", header_len));
    }
    let mut header = vec![0u8; header_len];
    input.read_exact(&mut header)?;
    input.read_exact(&mut length)?;
    let payload_len = u32::from_be_bytes(length) as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(oversized("payload", payload_len));
    }
    let mut payload = vec![0u8; payload_len];
    input.read_exact(&mut payload)?;
    Ok(Some((header, payload)))
}

fn oversized(what: &str, len: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("a mavi host frame's {what} of {len} bytes is out of bounds"),
    )
}

fn read_exact_or_eof(input: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Decodes a frame's JSON header as `T`.
pub fn decode<T: for<'de> Deserialize<'de>>(header: &[u8]) -> io::Result<T> {
    serde_json::from_slice(header)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_and_retire_keep_their_frozen_shapes() {
        let hello = serde_json::to_value(Envelope {
            id: 1,
            request: Request::Hello {
                protocol: 1,
                build: "1.2.3".into(),
            },
        })
        .unwrap();
        assert_eq!(
            hello,
            serde_json::json!({"id": 1, "op": "hello", "protocol": 1, "build": "1.2.3"})
        );
        assert_eq!(
            serde_json::to_value(Envelope {
                id: 2,
                request: Request::Retire,
            })
            .unwrap(),
            serde_json::json!({"id": 2, "op": "retire"})
        );
        let reply = serde_json::to_value(HostFrame::Reply {
            id: 1,
            ok: Some(
                serde_json::to_value(Hello {
                    protocol: 1,
                    build: "1.2.3".into(),
                    pid: 42,
                    sessions: 3,
                })
                .unwrap(),
            ),
            error: None,
        })
        .unwrap();
        assert_eq!(
            reply,
            serde_json::json!({
                "kind": "reply",
                "id": 1,
                "ok": {"protocol": 1, "build": "1.2.3", "pid": 42, "sessions": 3}
            })
        );
    }

    #[test]
    fn frames_round_trip_and_reject_oversized_headers() {
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &Envelope {
                id: 7,
                request: Request::List,
            },
            b"",
        )
        .unwrap();
        write_frame(
            &mut wire,
            &HostFrame::Event {
                name: "mavi-status".into(),
                payload: serde_json::json!({"id": "mavi-1", "reconnecting": true}),
            },
            b"",
        )
        .unwrap();
        let mut input = wire.as_slice();
        let (hdr1, pay1) = read_frame(&mut input).unwrap().unwrap();
        assert!(matches!(
            decode::<Envelope>(&hdr1).unwrap().request,
            Request::List
        ));
        assert!(pay1.is_empty());
        let (hdr2, pay2) = read_frame(&mut input).unwrap().unwrap();
        assert_eq!(
            decode::<HostFrame>(&hdr2).unwrap(),
            HostFrame::Event {
                name: "mavi-status".into(),
                payload: serde_json::json!({"id": "mavi-1", "reconnecting": true}),
            }
        );
        assert!(pay2.is_empty());
        assert!(read_frame(&mut input).unwrap().is_none());

        // Zero-length header is rejected.
        let mut bad = 0u32.to_be_bytes().as_slice();
        assert!(read_frame(&mut bad).is_err());
    }
}
