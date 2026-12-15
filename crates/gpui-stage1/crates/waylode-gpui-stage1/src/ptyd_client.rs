//! Wire-compatible client for headless `waylode-ptyd` (Protocol 6).
//!
//! Connects the isolated Stage 1 GPUI terminal pane to the existing
//! `waylode-ptyd` daemon (`src-tauri/src/bin/waylode-ptyd.rs`) over its
//! Unix-domain `SOCK_STREAM` socket without linking `waylode_lib` or Tauri.
//!
//! Frame format (`src-tauri/src/terminal/host/proto.rs`):
//! - 4-byte big-endian JSON header length (<= 512 KiB)
//! - UTF-8 JSON header bytes
//! - 4-byte big-endian raw payload length (<= 64 KiB)
//! - Raw payload bytes (output or keystrokes, never base64-encoded)

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::Path;

/// Wire protocol version spoken by `waylode-ptyd` (`src-tauri/src/terminal/host/proto.rs`).
pub const PTYD_PROTOCOL: u32 = 6;

/// Maximum JSON header size accepted by `waylode-ptyd`.
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Maximum raw payload size accepted by `waylode-ptyd`.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Minimal subset of `waylode-ptyd` requests needed for Stage 1 terminal parity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PtydRequest {
    Hello {
        protocol: u32,
        build: String,
    },
    Retire,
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
    Attach {
        session: String,
        rows: u16,
        cols: u16,
    },
    Detach {
        session: String,
    },
    List,
}

/// Request envelope carrying a monotonic correlation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: PtydRequest,
}

/// Subset of `HostFrame` messages emitted by `waylode-ptyd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame {
    Reply {
        id: u64,
        #[serde(default)]
        ok: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
    Output {
        session: String,
    },
    End {
        session: String,
    },
    Loss {
        loss: Value,
    },
    Notice {
        notice: Value,
    },
    ScanDrops {
        dropped: u64,
    },
    Exit {
        ended: Value,
    },
}

/// Frozen answer to `PtydRequest::Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReply {
    pub protocol: u32,
    pub build: String,
    pub pid: u32,
    pub sessions: usize,
}

/// Writes one framed message (`header_len | header_json | payload_len | payload`) to `writer`.
pub fn write_frame<W: Write, T: Serialize>(
    writer: &mut W,
    header: &T,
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
    writer.write_all(&(header_bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&header_bytes)?;
    writer.write_all(&(payload.len() as u32).to_be_bytes())?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    writer.flush()
}

/// Reads one framed message from `reader`, enforcing `waylode-ptyd`'s size limits.
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> io::Result<(T, Vec<u8>)> {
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
    let header: T = serde_json::from_slice(&header_bytes)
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
    if payload_len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok((header, payload))
}

/// Blocking Unix-socket client for `waylode-ptyd`.
#[cfg(unix)]
pub struct PtydClient {
    stream: std::os::unix::net::UnixStream,
    next_id: u64,
}

#[cfg(unix)]
impl PtydClient {
    /// Connects to a running `waylode-ptyd` socket path.
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = std::os::unix::net::UnixStream::connect(socket_path)?;
        Ok(Self { stream, next_id: 1 })
    }

    /// Wraps an already-connected Unix stream (used by in-process protocol tests).
    pub fn from_stream(stream: std::os::unix::net::UnixStream) -> Self {
        Self { stream, next_id: 1 }
    }

    /// Sends a request with optional raw payload and returns its assigned request ID.
    pub fn send_request(&mut self, request: PtydRequest, payload: &[u8]) -> io::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let envelope = RequestEnvelope { id, request };
        write_frame(&mut self.stream, &envelope, payload)?;
        Ok(id)
    }

    /// Performs the frozen `Hello` handshake with `waylode-ptyd`.
    pub fn hello(&mut self, build: impl Into<String>) -> io::Result<HelloReply> {
        let id = self.send_request(
            PtydRequest::Hello {
                protocol: PTYD_PROTOCOL,
                build: build.into(),
            },
            &[],
        )?;
        let (frame, _payload) = self.read_frame()?;
        match frame {
            HostFrame::Reply {
                id: reply_id,
                ok: Some(val),
                error: None,
            } if reply_id == id => serde_json::from_value(val)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
            HostFrame::Reply {
                error: Some(err), ..
            } => Err(io::Error::other(format!(
                "waylode-ptyd refused hello: {err}"
            ))),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected frame in hello reply: {other:?}"),
            )),
        }
    }

    /// Sends raw UTF-8/VT keystroke bytes for `session`.
    pub fn write_input(&mut self, session: impl Into<String>, bytes: &[u8]) -> io::Result<u64> {
        self.send_request(
            PtydRequest::Write {
                session: session.into(),
            },
            bytes,
        )
    }

    /// Sends a PTY resize request for `session`.
    pub fn resize(&mut self, session: impl Into<String>, rows: u16, cols: u16) -> io::Result<u64> {
        self.send_request(
            PtydRequest::Resize {
                session: session.into(),
                rows,
                cols,
            },
            &[],
        )
    }

    /// Acknowledges `bytes` of rendered output so `waylode-ptyd`'s flow-control window advances.
    pub fn ack(&mut self, session: impl Into<String>, bytes: usize) -> io::Result<u64> {
        self.send_request(
            PtydRequest::Ack {
                session: session.into(),
                bytes,
            },
            &[],
        )
    }

    /// Reads the next frame and its raw payload from `waylode-ptyd`.
    pub fn read_frame(&mut self) -> io::Result<(HostFrame, Vec<u8>)> {
        read_frame(&mut self.stream)
    }
}

/// Non-Unix stub: `waylode-ptyd` currently runs only on Unix hosts.
#[cfg(not(unix))]
pub struct PtydClient;

#[cfg(not(unix))]
impl PtydClient {
    pub fn connect(_socket_path: &Path) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "waylode-ptyd Unix socket client is only supported on Unix platforms",
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn hello_write_output_and_ack_round_trip() {
        let (client_sock, mut server_sock) = UnixStream::pair().expect("unix socket pair");
        let mut client = PtydClient::from_stream(client_sock);

        let server = std::thread::spawn(move || {
            let (req, payload): (RequestEnvelope, Vec<u8>) =
                read_frame(&mut server_sock).expect("read hello");
            assert!(payload.is_empty());
            assert_eq!(req.id, 1);
            assert!(matches!(
                req.request,
                PtydRequest::Hello {
                    protocol: PTYD_PROTOCOL,
                    ..
                }
            ));

            let reply = HostFrame::Reply {
                id: req.id,
                ok: Some(
                    serde_json::to_value(HelloReply {
                        protocol: PTYD_PROTOCOL,
                        build: "stage1-mock".into(),
                        pid: 4242,
                        sessions: 1,
                    })
                    .unwrap(),
                ),
                error: None,
            };
            write_frame(&mut server_sock, &reply, &[]).expect("write hello reply");

            let (write_req, write_payload): (RequestEnvelope, Vec<u8>) =
                read_frame(&mut server_sock).expect("read write");
            assert_eq!(write_payload, b"echo hello\n");
            assert!(matches!(write_req.request, PtydRequest::Write { .. }));

            write_frame(
                &mut server_sock,
                &HostFrame::Output {
                    session: "s1".into(),
                },
                b"hello\r\n",
            )
            .expect("write output");

            let (ack_req, _): (RequestEnvelope, Vec<u8>) =
                read_frame(&mut server_sock).expect("read ack");
            assert_eq!(
                ack_req.request,
                PtydRequest::Ack {
                    session: "s1".into(),
                    bytes: 7
                }
            );
        });

        let hello = client.hello("waylode-gpui-stage1").expect("hello ok");
        assert_eq!(hello.protocol, PTYD_PROTOCOL);
        assert_eq!(hello.sessions, 1);

        client.write_input("s1", b"echo hello\n").expect("write ok");
        let (frame, output) = client.read_frame().expect("read output");
        assert_eq!(
            frame,
            HostFrame::Output {
                session: "s1".into()
            }
        );
        assert_eq!(output, b"hello\r\n");

        client.ack("s1", output.len()).expect("ack ok");
        server.join().expect("server thread finished");
    }

    #[test]
    fn rejects_oversized_payload() {
        let mut sink = Vec::new();
        let oversized = vec![0u8; MAX_PAYLOAD_BYTES + 1];
        let err = write_frame(
            &mut sink,
            &RequestEnvelope {
                id: 1,
                request: PtydRequest::Write {
                    session: "s1".into(),
                },
            },
            &oversized,
        )
        .expect_err("oversized payload must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
