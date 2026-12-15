//! Shared wire protocol, connection roles, capability flags, and binary
//! framing codec for `waylode-ptyd`.
//!
//! Lightweight and free of `waylode_lib`, Tauri, GUI, or async runtime
//! dependencies so standalone terminal clients (such as a Stage 1 GPUI pane)
//! and the `waylode-ptyd` daemon compile against a single protocol definition
//! without pulling in the desktop application graph.
//!
//! ## Wire format
//!
//! Each frame is:
//! `4-byte BE header_len || header_json || 4-byte BE payload_len || raw_payload`.
//!
//! Output and keystrokes travel as the raw binary payload rather than inside
//! the JSON header.
//!
//! ## Frozen shapes
//!
//! [`Request::Hello`] and [`Request::Retire`], along with [`Hello`] (when its
//! optional `HelloPeer` fields are `None`) and [`Retired`], are frozen across
//! protocol versions for legacy daemon discovery and upgrade retirement.

#![deny(missing_docs)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};

/// Wire protocol version spoken by `waylode-ptyd`.
///
/// - 3 added `Request::Transcript`
/// - 4 added child-orchestration lineage, `Telemetry`, `SetAgentMeta`,
///   `OrchestrationSnapshot`, and `TranscriptTail::total_bytes`
/// - 5 added the `screen` notice channel and prompt fields of `Telemetry`
/// - 6 added `SpawnRequest.isolation` and backward-compatible `HelloPeer`
///   role/capability negotiation for concurrent read-only observers
pub const PROTOCOL: u32 = 6;

/// Longest JSON header accepted (512 KiB).
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Longest raw payload accepted (64 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Connection role in multi-client `waylode-ptyd`.
///
/// - [`ClientRole::Controller`]: primary interactive client (such as the
///   shipping Tauri app or an isolated interactive test client); permitted to
///   spawn, kill, resize, and write to PTYs.
/// - [`ClientRole::Observer`]: concurrent non-resizing observer; receives live
///   PTY output and lifecycle frames without resizing the PTY or disrupting
///   the active controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    /// Primary interactive controller permitted to resize PTYs and manage
    /// session lifecycle.
    #[default]
    Controller,
    /// Concurrent read-only, non-resizing observer.
    Observer,
}

impl ClientRole {
    /// Canonical wire string representation (`"controller"` or `"observer"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Controller => "controller",
            Self::Observer => "observer",
        }
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Explicit capability mask negotiated during [`Request::HelloPeer`] and
/// enforced by the `waylode-ptyd` daemon.
///
/// Capability escalation beyond the role ceiling always fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapabilityFlags {
    /// Observe live PTY output, list sessions, read transcripts/telemetry/context,
    /// and attach without resizing.
    #[serde(default)]
    pub read_only: bool,
    /// Send [`Request::Write`] input bytes to a PTY.
    #[serde(default, skip_serializing_if = "is_false")]
    pub write_input: bool,
    /// Full controller capabilities (`Spawn`, `Kill`, `StopAll`, `Resize`,
    /// `Write`, `Forget`, `Detach`/`DetachAll`, `SetAgentMeta`, `Hold`,
    /// `Release`, `Limit`, `Stall`, `Background`, `Ack`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_control: bool,
}

impl CapabilityFlags {
    /// No capabilities enabled.
    pub const NONE: Self = Self {
        read_only: false,
        write_input: false,
        full_control: false,
    };

    /// Strict read-only observer capabilities.
    pub const READ_ONLY: Self = Self {
        read_only: true,
        write_input: false,
        full_control: false,
    };

    /// Full controller capabilities.
    pub const CONTROLLER_ALL: Self = Self {
        read_only: true,
        write_input: true,
        full_control: true,
    };

    /// Default capability set implied by `role` when a peer omits explicit
    /// `capabilities` in [`Request::HelloPeer`].
    pub const fn for_role(role: ClientRole) -> Self {
        match role {
            ClientRole::Observer => Self::READ_ONLY,
            ClientRole::Controller => Self::CONTROLLER_ALL,
        }
    }

    /// Maximum capability ceiling permitted for `role`.
    ///
    /// A Stage 1 [`ClientRole::Observer`] connection is strictly read-only and
    /// never granted `write_input` or `full_control`.
    pub const fn ceiling_for_role(role: ClientRole) -> Self {
        match role {
            ClientRole::Observer => Self::READ_ONLY,
            ClientRole::Controller => Self::CONTROLLER_ALL,
        }
    }

    /// Returns the intersection (logical AND) of `self` and `other`.
    pub const fn intersection(self, other: Self) -> Self {
        Self {
            read_only: self.read_only && other.read_only,
            write_input: self.write_input && other.write_input,
            full_control: self.full_control && other.full_control,
        }
    }

    /// Returns the union (logical OR) of `self` and `other`.
    pub const fn union(self, other: Self) -> Self {
        Self {
            read_only: self.read_only || other.read_only,
            write_input: self.write_input || other.write_input,
            full_control: self.full_control || other.full_control,
        }
    }

    /// Clamps `self` to the role ceiling for `role`, ensuring `read_only`
    /// remains enabled whenever any capability is granted.
    pub const fn clamp_for_role(self, role: ClientRole) -> Self {
        let clamped = self.intersection(Self::ceiling_for_role(role));
        Self {
            read_only: clamped.read_only || clamped.write_input || clamped.full_control,
            ..clamped
        }
    }

    /// True if every capability enabled in `other` is also enabled in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (!other.read_only || self.read_only)
            && (!other.write_input || self.write_input)
            && (!other.full_control || self.full_control)
    }

    /// True when read-only observation operations are permitted.
    pub const fn can_read(self) -> bool {
        self.read_only || self.write_input || self.full_control
    }

    /// True when PTY input writes are permitted.
    pub const fn can_write_input(self) -> bool {
        self.write_input || self.full_control
    }

    /// True when full controller operations are permitted.
    pub const fn has_full_control(self) -> bool {
        self.full_control
    }
}

/// Client → host request. Every request gets exactly one reply.
///
/// Parameterized over `S` (spawn request payload) and `M` (agent session
/// metadata payload) so lightweight clients default to [`serde_json::Value`]
/// while `waylode-ptyd` uses its strongly typed internal structs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request<S = Value, M = Value> {
    /// Frozen. Answered with [`Hello`]. Introduces a [`ClientRole::Controller`] peer.
    Hello {
        /// Wire protocol version.
        protocol: u32,
        /// Client build identifier.
        build: String,
    },
    /// Multi-client peer handshake with explicit [`ClientRole`] and optional
    /// [`CapabilityFlags`]. Answered with [`Hello`].
    HelloPeer {
        /// Wire protocol version.
        protocol: u32,
        /// Client build identifier.
        build: String,
        /// Requested connection role.
        #[serde(default)]
        role: ClientRole,
        /// Requested capability mask (defaults to `CapabilityFlags::for_role(role)`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<CapabilityFlags>,
    },
    /// Frozen. A host with no sessions exits; one with sessions stays and
    /// says how many. Answered with [`Retired`].
    Retire,
    /// Spawns a new PTY session.
    Spawn {
        /// Spawn specification payload.
        request: S,
    },
    /// The payload is the raw bytes to type into `session`.
    Write {
        /// Target session identifier.
        session: String,
    },
    /// Resizes a live PTY session.
    Resize {
        /// Target session identifier.
        session: String,
        /// Terminal rows.
        rows: u16,
        /// Terminal columns.
        cols: u16,
    },
    /// The view painted `bytes` of `session`'s output.
    Ack {
        /// Target session identifier.
        session: String,
        /// Number of output bytes acknowledged.
        bytes: usize,
    },
    /// Detaches from `session`.
    Detach {
        /// Target session identifier.
        session: String,
    },
    /// Detaches from all sessions.
    DetachAll,
    /// Attaches to `session` at `(rows, cols)` (or non-resizing observe for
    /// [`ClientRole::Observer`] connections).
    Attach {
        /// Target session identifier.
        session: String,
        /// Viewport rows (ignored for read-only observers).
        rows: u16,
        /// Viewport columns (ignored for read-only observers).
        cols: u16,
    },
    /// Attaches to the session tracked under `run_id`.
    AttachTracked {
        /// Tracked run identifier.
        run_id: String,
        /// Viewport rows.
        rows: u16,
        /// Viewport columns.
        cols: u16,
    },
    /// Terminates a single session.
    Kill {
        /// Target session identifier.
        session: String,
    },
    /// Terminates every live session.
    StopAll,
    /// Lists live sessions held by the host.
    List,
    /// Queries runtime context for `session`.
    Context {
        /// Target session identifier.
        session: String,
    },
    /// Lightweight foreground process probe.
    Foreground {
        /// Target session identifier.
        session: String,
    },
    /// Queries listening ports for `session`.
    ListeningPorts {
        /// Target session identifier.
        session: String,
    },
    /// Marks sessions as backgrounded for output pacing.
    Background {
        /// Session identifiers currently in the background.
        sessions: Vec<String>,
    },
    /// Updates maximum live session count.
    Limit {
        /// New session limit.
        limit: usize,
    },
    /// Updates output stall timeout in milliseconds.
    Stall {
        /// Stall timeout in milliseconds.
        ms: u64,
    },
    /// Lists recorded exits not yet forgotten.
    Receipts,
    /// Forgets a recorded exit receipt.
    Forget {
        /// Session identifier to forget.
        session: String,
    },
    /// Queries reader wakeup count for `session`.
    Wakeups {
        /// Target session identifier.
        session: String,
    },
    /// Queries current PTY dimensions for `session`.
    Size {
        /// Target session identifier.
        session: String,
    },
    /// Test-only master hold.
    Hold {
        /// Target session identifier.
        session: String,
    },
    /// Releases a test-only master hold.
    Release {
        /// Target session identifier.
        session: String,
    },
    /// Reads the newest `max_bytes` of saved output without attaching.
    Transcript {
        /// Target session identifier.
        session: String,
        /// Maximum bytes to return.
        max_bytes: usize,
        /// Whether to redact secrets before returning bytes.
        #[serde(default)]
        redact: bool,
        /// Optional specific run identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Current OSC 7 / 133 / 7501 + loopback readiness snapshot.
    Telemetry {
        /// Target session identifier.
        session: String,
    },
    /// Persists `SessionStart` metadata inside `waylode-ptyd`.
    SetAgentMeta {
        /// Target session identifier.
        session: String,
        /// Agent metadata payload.
        meta: M,
    },
    /// Returns orchestration lineage, telemetry, and agent metadata snapshot.
    OrchestrationSnapshot,
}

/// A request with the monotonic `id` its reply will carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<S = Value, M = Value> {
    /// Monotonic client request identifier echoed in [`HostFrame::Reply`].
    pub id: u64,
    /// Flattened request fields (`op`, etc.).
    #[serde(flatten)]
    pub request: Request<S, M>,
}

/// Host → client frame header.
///
/// Parameterized over `L` (loss payload), `N` (notice payload), and `E` (ended
/// payload) so lightweight clients default to [`serde_json::Value`] while
/// `waylode-ptyd` uses its strongly typed wire structs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame<L = Value, N = Value, E = Value> {
    /// The answer to request `id`: `ok` or `error`, never both.
    Reply {
        /// Echoed request identifier.
        id: u64,
        /// Optional JSON success value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        /// Optional error message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The binary payload is output for `session`'s current view.
    Output {
        /// Source session identifier.
        session: String,
    },
    /// `session` will send nothing more; its exit follows.
    End {
        /// Source session identifier.
        session: String,
    },
    /// Output loss notification.
    Loss {
        /// Loss payload.
        loss: L,
    },
    /// Terminal notice (bell, OSC 9/777/99/7501, screen, exit).
    Notice {
        /// Notice payload.
        notice: N,
    },
    /// Scanner drop counter notification.
    ScanDrops {
        /// Number of dropped notices.
        dropped: u64,
    },
    /// Session exit notification.
    Exit {
        /// Exit payload.
        ended: E,
    },
}

/// Answer to [`Request::Hello`] and [`Request::HelloPeer`].
///
/// For legacy [`Request::Hello`], `role` and `granted_capabilities` are `None`
/// and omitted on the wire so the reply shape remains strictly frozen across
/// versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Protocol version spoken by the host.
    pub protocol: u32,
    /// Host build identifier.
    pub build: String,
    /// Host process ID.
    pub pid: u32,
    /// Number of currently live sessions.
    pub sessions: usize,
    /// Assigned connection role (populated for `HelloPeer` replies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ClientRole>,
    /// Granted capability mask (populated for `HelloPeer` replies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_capabilities: Option<CapabilityFlags>,
}

/// Answer to [`Request::Retire`]. Frozen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    /// Whether the host accepted the retirement request.
    pub retired: bool,
    /// Number of live sessions remaining.
    pub sessions: usize,
}

/// Returns the versioned Unix socket filename for `protocol` (`ptyd-v{protocol}.sock`).
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// Encodes one length-prefixed `waylode-ptyd` binary frame into a `Vec<u8>`:
/// `u32_be(header_len) || header_json || u32_be(payload_len) || payload`.
pub fn encode_frame<H: Serialize>(header: &H, payload: &[u8]) -> io::Result<Vec<u8>> {
    let header_bytes = serde_json::to_vec(header).map_err(io::Error::other)?;
    if header_bytes.is_empty()
        || header_bytes.len() > MAX_HEADER_BYTES
        || payload.len() > MAX_PAYLOAD_BYTES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a terminal host frame of {} + {} bytes is over its bound",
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
    Ok(frame)
}

/// Decodes one complete length-prefixed `waylode-ptyd` binary frame from `buf`.
///
/// Returns `Ok(Some((header, payload, bytes_consumed)))` when a full frame is
/// present, `Ok(None)` when more bytes are needed, or `Err` on malformed or
/// oversized lengths.
pub fn decode_frame<H: for<'de> Deserialize<'de>>(
    buf: &[u8],
) -> io::Result<Option<(H, Vec<u8>, usize)>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let header_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(oversized("header", header_len));
    }
    let payload_len_offset = 4 + header_len;
    if buf.len() < payload_len_offset + 4 {
        return Ok(None);
    }
    let payload_len = u32::from_be_bytes([
        buf[payload_len_offset],
        buf[payload_len_offset + 1],
        buf[payload_len_offset + 2],
        buf[payload_len_offset + 3],
    ]) as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(oversized("payload", payload_len));
    }
    let total_len = payload_len_offset + 4 + payload_len;
    if buf.len() < total_len {
        return Ok(None);
    }
    let header: H = decode(&buf[4..payload_len_offset])?;
    let payload = buf[payload_len_offset + 4..total_len].to_vec();
    Ok(Some((header, payload, total_len)))
}

/// Writes one frame in a single `write_all`, so frames written by different
/// threads under one lock never interleave.
pub fn write_frame(
    out: &mut impl Write,
    header: &impl Serialize,
    payload: &[u8],
) -> io::Result<()> {
    let frame = encode_frame(header, payload)?;
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one frame: its JSON header and its payload. `Ok(None)` is a clean
/// end of stream between frames; an end inside one is an error.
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
        format!("a terminal host frame's {what} of {len} bytes is out of bounds"),
    )
}

/// Fills `buf`, or reports a clean end of stream before its first byte.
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
    fn protocol_version_is_six() {
        assert_eq!(PROTOCOL, 6);
        assert_eq!(socket_name(PROTOCOL), "ptyd-v6.sock");
    }

    #[test]
    fn hello_and_retire_keep_frozen_wire_shapes() {
        let hello = serde_json::to_value(Envelope::<Value, Value> {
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
        let retire = serde_json::to_value(Envelope::<Value, Value> {
            id: 2,
            request: Request::Retire,
        })
        .unwrap();
        assert_eq!(retire, serde_json::json!({"id": 2, "op": "retire"}));

        let reply = serde_json::to_value(HostFrame::<Value, Value, Value>::Reply {
            id: 1,
            ok: Some(
                serde_json::to_value(Hello {
                    protocol: 9,
                    build: "b".into(),
                    pid: 4,
                    sessions: 2,
                    role: None,
                    granted_capabilities: None,
                })
                .unwrap(),
            ),
            error: None,
        })
        .unwrap();
        assert_eq!(
            reply,
            serde_json::json!({"kind": "reply", "id": 1, "ok": {"protocol": 9, "build": "b", "pid": 4, "sessions": 2}})
        );
    }

    #[test]
    fn hello_peer_round_trips_for_controller_and_observer() {
        let observer_env = Envelope::<Value, Value> {
            id: 3,
            request: Request::HelloPeer {
                protocol: PROTOCOL,
                build: "gpui-stage1".into(),
                role: ClientRole::Observer,
                capabilities: Some(CapabilityFlags::READ_ONLY),
            },
        };
        let wire = serde_json::to_value(&observer_env).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "id": 3,
                "op": "hello_peer",
                "protocol": 6,
                "build": "gpui-stage1",
                "role": "observer",
                "capabilities": {"read_only": true}
            })
        );
        assert_eq!(
            serde_json::from_value::<Envelope>(wire).unwrap(),
            observer_env
        );

        let default_role: Envelope = serde_json::from_value(serde_json::json!({
            "id": 4,
            "op": "hello_peer",
            "protocol": 6,
            "build": "test"
        }))
        .unwrap();
        assert_eq!(
            default_role.request,
            Request::HelloPeer {
                protocol: 6,
                build: "test".into(),
                role: ClientRole::Controller,
                capabilities: None,
            }
        );
    }

    #[test]
    fn capability_flags_clamp_observer_to_read_only() {
        let clamped = CapabilityFlags::CONTROLLER_ALL.clamp_for_role(ClientRole::Observer);
        assert_eq!(clamped, CapabilityFlags::READ_ONLY);
        assert!(clamped.can_read());
        assert!(!clamped.can_write_input());
        assert!(!clamped.has_full_control());

        let ctrl = CapabilityFlags::CONTROLLER_ALL.clamp_for_role(ClientRole::Controller);
        assert_eq!(ctrl, CapabilityFlags::CONTROLLER_ALL);
        assert!(ctrl.has_full_control());
        assert!(ctrl.can_write_input());
        assert!(ctrl.contains(CapabilityFlags::READ_ONLY));
        assert!(!CapabilityFlags::READ_ONLY.contains(CapabilityFlags::CONTROLLER_ALL));
    }

    #[test]
    fn frame_codec_round_trips_and_rejects_oversized_or_truncated() {
        let env = Envelope::<Value, Value> {
            id: 7,
            request: Request::Write {
                session: "term-1-a".into(),
            },
        };
        let encoded = encode_frame(&env, b"\x1b[A\xff").unwrap();
        let (decoded, payload, consumed): (Envelope, Vec<u8>, usize) =
            decode_frame(&encoded).unwrap().unwrap();
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, env);
        assert_eq!(payload, b"\x1b[A\xff");

        let mut wire = Vec::new();
        write_frame(&mut wire, &env, b"abc").unwrap();
        for cut in 1..wire.len() {
            let mut slice = &wire[..cut];
            assert!(read_frame(&mut slice).is_err(), "cut at {cut}");
        }
        assert!(write_frame(&mut Vec::new(), &1, &vec![0; MAX_PAYLOAD_BYTES + 1]).is_err());
    }
}
