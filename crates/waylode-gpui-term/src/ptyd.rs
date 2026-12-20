// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Direct Unix-socket client for `waylode-ptyd` matching `PROTOCOL = 6` on `main`.
//!
//! Framing mirrors `src-tauri/src/terminal/host/proto.rs`:
//! - 4-byte big-endian JSON header length (`1..=512 KiB`)
//! - UTF-8 JSON header (`Envelope` for app -> host, `HostFrame` for host -> app)
//! - 4-byte big-endian raw payload length (`0..=64 KiB`)
//! - Raw payload bytes (never base64-encoded on the socket)

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Current `waylode-ptyd` wire protocol version on `main` (`src-tauri/src/terminal/host/proto.rs`).
pub const PROTOCOL: u32 = 6;

/// Maximum JSON header length accepted by `waylode-ptyd` (512 KiB).
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Maximum raw payload length accepted by `waylode-ptyd` (64 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Returns the versioned Unix socket filename for `protocol` (`ptyd-v6.sock`).
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// Working-directory placement for a spawned session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Place {
    Repo {
        repo_path: String,
        start_dir: Option<String>,
    },
    Task {
        cwd: String,
    },
}

/// Spawn request matching `src-tauri/src/terminal/mod.rs` (`PROTOCOL = 6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    pub session_id: String,
    pub place: Place,
    pub rows: u16,
    pub cols: u16,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
}

/// App -> host request frames for `PROTOCOL = 6`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request {
    Hello {
        protocol: u32,
        build: String,
    },
    Retire,
    Spawn {
        request: SpawnRequest,
    },
    Write {
        session: String,
    },
    Resize {
        session: String,
        rows: u16,
        cols: u16,
    },
    Ack {
        session: String,
        bytes: usize,
    },
    Detach {
        session: String,
    },
    DetachAll,
    Attach {
        session: String,
        rows: u16,
        cols: u16,
    },
    Kill {
        session: String,
    },
    List,
}

/// Request paired with its monotonically increasing correlation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// Answer to [`Request::Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub build: String,
    pub pid: u32,
    pub sessions: usize,
}

/// Answer to [`Request::Retire`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub retired: bool,
    pub sessions: usize,
}

/// Spawned session descriptor returned by `Spawn` and `Attach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpawned {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
}

/// Answer to [`Request::Spawn`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnReply {
    pub spawned: TerminalSpawned,
    pub process: Option<(u32, String)>,
    pub process_error: Option<String>,
}

/// Output-loss notification payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalLossPayload {
    pub id: String,
    pub message: String,
}

/// Session exit notification payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExitPayload {
    pub id: String,
    pub exit_code: Option<i32>,
    pub signal: String,
    pub error: Option<String>,
    pub reaped: bool,
    pub ended_by_gitpulse: bool,
}

/// Wire wrapper for exit events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEnded {
    pub payload: TerminalExitPayload,
    pub ended_by_gitpulse: bool,
    pub program: String,
    pub cwd: String,
    pub run_id: Option<String>,
}

/// Host -> app frames for `PROTOCOL = 6`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame {
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Output {
        session: String,
    },
    End {
        session: String,
    },
    Loss {
        loss: TerminalLossPayload,
    },
    Notice {
        notice: serde_json::Value,
    },
    ScanDrops {
        dropped: u64,
    },
    Exit {
        ended: WireEnded,
    },
}

/// Writes one framed message in a single `write_all` call.
pub fn write_frame(
    out: &mut impl Write,
    header: &impl Serialize,
    payload: &[u8],
) -> io::Result<()> {
    let header_bytes = serde_json::to_vec(header).map_err(io::Error::other)?;
    if header_bytes.len() > MAX_HEADER_BYTES || payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "terminal host frame of {} + {} bytes exceeds protocol bounds",
                header_bytes.len(),
                payload.len()
            ),
        ));
    }
    let mut frame = Vec::with_capacity(8 + header_bytes.len() + payload.len());
    frame.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one framed message. Returns `Ok(None)` on a clean EOF between frames.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    if !read_exact_or_eof(input, &mut len_buf)? {
        return Ok(None);
    }
    let header_len = u32::from_be_bytes(len_buf) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("terminal host frame header length {header_len} out of bounds"),
        ));
    }
    let mut header = vec![0u8; header_len];
    input.read_exact(&mut header)?;
    input.read_exact(&mut len_buf)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("terminal host frame payload length {payload_len} out of bounds"),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    input.read_exact(&mut payload)?;
    Ok(Some((header, payload)))
}

fn read_exact_or_eof(input: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

/// Decodes a frame's JSON header as `T`.
pub fn decode<T: for<'de> Deserialize<'de>>(header: &[u8]) -> io::Result<T> {
    serde_json::from_slice(header).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Direct Unix-socket client for `waylode-ptyd` (`PROTOCOL = 6`).
#[cfg(unix)]
pub struct PtydClient {
    stream: UnixStream,
    next_id: AtomicU64,
    host_hello: Hello,
}

#[cfg(unix)]
impl PtydClient {
    /// Connects to a `waylode-ptyd` Unix socket and verifies `PROTOCOL == 6`.
    pub fn connect(socket_path: impl AsRef<Path>, build: impl Into<String>) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        Self::from_stream(stream, build.into())
    }

    /// Performs the `PROTOCOL = 6` `Hello` handshake over an already-connected `UnixStream`.
    pub fn from_stream(mut stream: UnixStream, build: String) -> io::Result<Self> {
        let hello_env = Envelope {
            id: 1,
            request: Request::Hello {
                protocol: PROTOCOL,
                build,
            },
        };
        write_frame(&mut stream, &hello_env, &[])?;
        let Some((header, _payload)) = read_frame(&mut stream)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "waylode-ptyd closed connection during Hello handshake",
            ));
        };
        let frame: HostFrame = decode(&header)?;
        let hello = match frame {
            HostFrame::Reply {
                id: 1,
                ok: Some(val),
                error: None,
            } => serde_json::from_value::<Hello>(val)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?,
            HostFrame::Reply {
                error: Some(err), ..
            } => return Err(io::Error::other(err)),
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected frame during Hello handshake: {other:?}"),
                ));
            }
        };
        if hello.protocol != PROTOCOL {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "protocol mismatch: client expects {PROTOCOL}, host speaks {}",
                    hello.protocol
                ),
            ));
        }
        Ok(Self {
            stream,
            next_id: AtomicU64::new(2),
            host_hello: hello,
        })
    }

    /// Returns the host's `Hello` metadata.
    pub fn host_hello(&self) -> &Hello {
        &self.host_hello
    }

    /// Sends a request with raw payload bytes and returns the request correlation ID.
    pub fn send_request(&mut self, request: Request, payload: &[u8]) -> io::Result<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env = Envelope { id, request };
        write_frame(&mut self.stream, &env, payload)?;
        Ok(id)
    }

    /// Writes raw bytes (keystrokes or PTY query replies) to `session`, chunked to `MAX_PAYLOAD_BYTES`.
    pub fn write_pty(&mut self, session: &str, bytes: &[u8]) -> io::Result<Vec<u64>> {
        let mut ids = Vec::new();
        for chunk in bytes.chunks(MAX_PAYLOAD_BYTES) {
            let id = self.send_request(
                Request::Write {
                    session: session.to_owned(),
                },
                chunk,
            )?;
            ids.push(id);
        }
        Ok(ids)
    }

    /// Sends an output credit acknowledgement for `bytes` painted on `session`.
    pub fn ack(&mut self, session: &str, bytes: usize) -> io::Result<u64> {
        self.send_request(
            Request::Ack {
                session: session.to_owned(),
                bytes,
            },
            &[],
        )
    }

    /// Resizes `session` to `rows` x `cols`.
    pub fn resize(&mut self, session: &str, rows: u16, cols: u16) -> io::Result<u64> {
        self.send_request(
            Request::Resize {
                session: session.to_owned(),
                rows,
                cols,
            },
            &[],
        )
    }

    /// Attaches to an existing `waylode-ptyd` session.
    pub fn attach(&mut self, session: &str, rows: u16, cols: u16) -> io::Result<u64> {
        self.send_request(
            Request::Attach {
                session: session.to_owned(),
                rows,
                cols,
            },
            &[],
        )
    }

    /// Attaches to an existing `waylode-ptyd` session and waits for the correlated
    /// `HostFrame::Reply` confirming or rejecting attachment.
    ///
    /// Any frames arriving before the correlated reply (such as historical ring
    /// replay `Output` or `Loss` notifications) are passed to `on_pre_reply` so
    /// the caller can feed replay without emitting live PTY query replies.
    pub fn attach_and_wait<F>(
        &mut self,
        session: &str,
        rows: u16,
        cols: u16,
        mut on_pre_reply: F,
    ) -> io::Result<serde_json::Value>
    where
        F: FnMut(HostFrame, Vec<u8>),
    {
        let attach_id = self.attach(session, rows, cols)?;
        loop {
            let Some((frame, payload)) = self.read_next()? else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "waylode-ptyd closed connection while attaching to session",
                ));
            };
            match frame {
                HostFrame::Reply { id, ok, error } if id == attach_id => {
                    if let Some(err) = error {
                        return Err(io::Error::other(format!(
                            "waylode-ptyd rejected attach: {err}"
                        )));
                    }
                    return ok.ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "waylode-ptyd returned empty attach reply",
                        )
                    });
                }
                other => on_pre_reply(other, payload),
            }
        }
    }

    /// Reads the next `HostFrame` and its raw payload from `waylode-ptyd`.
    pub fn read_next(&mut self) -> io::Result<Option<(HostFrame, Vec<u8>)>> {
        let Some((header, payload)) = read_frame(&mut self.stream)? else {
            return Ok(None);
        };
        let frame: HostFrame = decode(&header)?;
        Ok(Some((frame, payload)))
    }

    /// Clones the underlying `UnixStream` so a dedicated reader thread can pump output.
    pub fn try_clone_stream(&self) -> io::Result<UnixStream> {
        self.stream.try_clone()
    }

    /// Shuts down the underlying socket so the daemon releases the app connection slot.
    pub fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(std::net::Shutdown::Both)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_matches_main_ptyd_v6() {
        assert_eq!(PROTOCOL, 6);
        assert_eq!(socket_name(PROTOCOL), "ptyd-v6.sock");
    }

    #[test]
    fn frame_round_trips_raw_binary_payload_without_base64() {
        let mut wire = Vec::new();
        let env = Envelope {
            id: 42,
            request: Request::Write {
                session: "term-1-a".into(),
            },
        };
        let raw = b"\x1b[6n\x00\xffhello";
        write_frame(&mut wire, &env, raw).unwrap();

        let mut cursor = wire.as_slice();
        let (header, payload) = read_frame(&mut cursor).unwrap().unwrap();
        let decoded: Envelope = decode(&header).unwrap();
        assert_eq!(decoded, env);
        assert_eq!(payload, raw);
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn spawn_request_omits_optional_protocol_6_fields_when_none() {
        let req = SpawnRequest {
            session_id: "term-1-a".into(),
            place: Place::Task { cwd: "/tmp".into() },
            rows: 24,
            cols: 80,
            program: None,
            args: None,
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        };
        let val = serde_json::to_value(Envelope {
            id: 1,
            request: Request::Spawn { request: req },
        })
        .unwrap();
        assert_eq!(val["op"], "spawn");
        assert!(val["request"].get("isolation").is_none());
        assert!(val["request"].get("parent_session_id").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn ptyd_client_handshakes_and_exchanges_output_over_unix_pair() {
        let (client_sock, mut server_sock) = UnixStream::pair().unwrap();

        let server = std::thread::spawn(move || {
            let (hdr, _payload) = read_frame(&mut server_sock).unwrap().unwrap();
            let env: Envelope = decode(&hdr).unwrap();
            assert_eq!(
                env.request,
                Request::Hello {
                    protocol: PROTOCOL,
                    build: "stage1-test".into()
                }
            );
            write_frame(
                &mut server_sock,
                &HostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "ptyd-test".into(),
                            pid: 1234,
                            sessions: 1,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                &[],
            )
            .unwrap();

            // Send an Output frame with raw bytes.
            write_frame(
                &mut server_sock,
                &HostFrame::Output {
                    session: "term-1-a".into(),
                },
                b"hello from ptyd\r\n",
            )
            .unwrap();

            // Expect a Write frame carrying a DSR reply back.
            let (hdr, payload) = read_frame(&mut server_sock).unwrap().unwrap();
            let env: Envelope = decode(&hdr).unwrap();
            assert_eq!(
                env.request,
                Request::Write {
                    session: "term-1-a".into()
                }
            );
            assert_eq!(payload, b"\x1b[1;1R");
        });

        let mut client = PtydClient::from_stream(client_sock, "stage1-test".into()).unwrap();
        assert_eq!(client.host_hello().protocol, 6);
        assert_eq!(client.host_hello().pid, 1234);

        let (frame, payload) = client.read_next().unwrap().unwrap();
        assert_eq!(
            frame,
            HostFrame::Output {
                session: "term-1-a".into()
            }
        );
        assert_eq!(payload, b"hello from ptyd\r\n");

        client.write_pty("term-1-a", b"\x1b[1;1R").unwrap();
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn attach_and_wait_collects_pre_reply_replay_and_rejects_errors() {
        let (client_sock, mut server_sock) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let (hdr, _) = read_frame(&mut server_sock).unwrap().unwrap();
            let hello_env: Envelope = decode(&hdr).unwrap();
            write_frame(
                &mut server_sock,
                &HostFrame::Reply {
                    id: hello_env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "ptyd-test".into(),
                            pid: 42,
                            sessions: 1,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                &[],
            )
            .unwrap();

            // First attach succeeds after sending a pre-reply replay Output frame.
            let (hdr, _) = read_frame(&mut server_sock).unwrap().unwrap();
            let attach_ok: Envelope = decode(&hdr).unwrap();
            write_frame(
                &mut server_sock,
                &HostFrame::Output {
                    session: "term-ok".into(),
                },
                b"replay-bytes",
            )
            .unwrap();
            write_frame(
                &mut server_sock,
                &HostFrame::Reply {
                    id: attach_ok.id,
                    ok: Some(serde_json::json!({ "id": "term-ok" })),
                    error: None,
                },
                &[],
            )
            .unwrap();

            // Second attach is rejected by the host.
            let (hdr, _) = read_frame(&mut server_sock).unwrap().unwrap();
            let attach_err: Envelope = decode(&hdr).unwrap();
            write_frame(
                &mut server_sock,
                &HostFrame::Reply {
                    id: attach_err.id,
                    ok: None,
                    error: Some("unknown session".into()),
                },
                &[],
            )
            .unwrap();
        });

        let mut client = PtydClient::from_stream(client_sock, "stage1-test".into()).unwrap();
        let mut replayed = Vec::new();
        let ok = client
            .attach_and_wait("term-ok", 24, 80, |frame, payload| {
                if let HostFrame::Output { session } = frame {
                    if session == "term-ok" {
                        replayed.extend_from_slice(&payload);
                    }
                }
            })
            .unwrap();
        assert_eq!(ok["id"], "term-ok");
        assert_eq!(replayed, b"replay-bytes");

        let err = client
            .attach_and_wait("term-missing", 24, 80, |_, _| {})
            .unwrap_err();
        let err_msg = err.to_string();
        assert!(err_msg.contains("unknown session"));
        assert!(!err_msg.contains("term-missing"));
        server.join().unwrap();
    }
}
