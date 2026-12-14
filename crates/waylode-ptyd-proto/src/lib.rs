//! Shared wire protocol, version/capability negotiation, and binary/NDJSON
//! codecs for `waylode-ptyd`.
//!
//! Lightweight and free of Tauri, GUI, or async runtime dependencies so
//! desktop, headless daemons, CLI/TUI clients, and mobile builds all compile
//! against a single protocol definition without drift.
//!
//! ## Wire formats
//!
//! - **Binary framed**: `4-byte BE header_len || header_json || 4-byte BE payload_len || raw_payload`.
//! - **NDJSON**: one JSON envelope per line with optional `payload_b64` (standard
//!   base64) or `payload` (UTF-8 string) fields.
//!
//! ## Frozen shapes
//!
//! [`Request::Hello`] and [`Request::Retire`], along with [`Hello`] (when its
//! optional negotiation fields are `None`) and [`Retired`], are frozen across
//! protocol versions for legacy daemon discovery and upgrade retirement.

#![deny(missing_docs)]

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, Read, Write};

/// Current wire protocol version spoken by `waylode-ptyd`.
///
/// - 3 added `Request::Transcript`
/// - 4 added child-orchestration lineage, `Telemetry`, `SetAgentMeta`,
///   `OrchestrationSnapshot`, and `TranscriptTail::total_bytes`
/// - 5 added the `screen` notice channel and prompt fields of `Telemetry`
/// - 6 added `SpawnRequest.isolation` and `HelloPeer` protocol range +
///   capability negotiation
/// - 7 added offset-indexed transcript push notifications
///   (`SubscribeTranscript`, `UnsubscribeTranscript`, `TranscriptRange`,
///   `HostFrame::TranscriptAdvanced`)
pub const PROTOCOL: u32 = 7;

/// Lowest protocol version this daemon/client can negotiate via `HelloPeer`.
///
/// Protocol-5 peers (such as older mobile builds) share the same framing,
/// `Write`, `Resize`, `Attach`, `Detach`, `List`, `Transcript`, and notice
/// shapes, differing only in optional v6 `SpawnRequest.isolation` and
/// capability negotiation fields.
pub const MIN_SUPPORTED_PROTOCOL: u32 = 5;

/// Longest JSON header accepted (512 KiB).
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Longest raw payload accepted (64 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Maximum leading MOTD/banner bytes skipped before refusing an SSH/stdio stream.
pub const MAX_MOTD_SKIP_BYTES: usize = 64 * 1024;

/// Maximum leading MOTD/banner lines skipped before refusing an SSH/stdio stream.
pub const MAX_MOTD_SKIP_LINES: usize = 128;

/// Flag bit on [`Request::Write`] marking automated/orchestrated input rather
/// than human keystrokes (`1 << 0`).
///
/// Automated writes never steal PTY dimensions (`herdr-core#69`), never clear
/// attention badges, and are ignored by `DraftGate` human-typing tracking.
pub const AUTOMATIC_INPUT: u32 = 1 << 0;

/// Connection role in multi-client `waylode-ptyd`.
///
/// - [`ClientRole::Controller`]: interactive desktop or primary controller; may
///   resize PTYs, spawn/kill sessions, and type into them.
/// - [`ClientRole::Observer`]: concurrent observer (e.g. mobile relay daemon or
///   read-only CLI watcher); receives live PTY output and lifecycle frames
///   without stealing PTY dimensions (`herdr-core#69`) or clearing attention
///   badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    /// Interactive controller permitted to resize PTYs and manage session lifecycle.
    #[default]
    Controller,
    /// Concurrent non-resizing observer.
    Observer,
}

impl ClientRole {
    /// Canonical CLI/wire string representation (`"controller"` or `"observer"`).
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

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Explicit capability mask negotiated during [`Request::HelloPeer`] and
/// enforced by both `waylode-ptyd connect` and the `waylode-ptyd` daemon.
///
/// Capability escalation beyond the bridge CLI flags or role ceiling always
/// fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapabilityFlags {
    /// Observe PTY output, list sessions, read transcripts/telemetry/context,
    /// and attach without resizing.
    #[serde(default)]
    pub read_only: bool,
    /// Send [`Request::Write`] (human or [`AUTOMATIC_INPUT`]) to a PTY.
    #[serde(default, skip_serializing_if = "is_false")]
    pub write_input: bool,
    /// Temporarily resize a PTY (`FitToPhone` mode via `SetRole` + `Resize`)
    /// without granting session lifecycle (`Spawn`, `Kill`, `StopAll`) control.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fit_to_phone_resize: bool,
    /// Full controller capabilities (`Spawn`, `Kill`, `StopAll`, `SetAgentMeta`,
    /// `Hold`, `Limit`, `Stall`, `Detach`/`DetachAll`, `Forget`, `Background`, `Ack`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_control: bool,
}

impl CapabilityFlags {
    /// No capabilities enabled.
    pub const NONE: Self = Self {
        read_only: false,
        write_input: false,
        fit_to_phone_resize: false,
        full_control: false,
    };

    /// Strict read-only observer capabilities.
    pub const READ_ONLY: Self = Self {
        read_only: true,
        write_input: false,
        fit_to_phone_resize: false,
        full_control: false,
    };

    /// Default interactive mobile capabilities: observe + write input +
    /// opt-in `FitToPhone` resize, without `Spawn`/`Kill`/`StopAll`.
    pub const MOBILE_INTERACTIVE: Self = Self {
        read_only: true,
        write_input: true,
        fit_to_phone_resize: true,
        full_control: false,
    };

    /// Full controller capabilities.
    pub const CONTROLLER_ALL: Self = Self {
        read_only: true,
        write_input: true,
        fit_to_phone_resize: true,
        full_control: true,
    };

    /// Default capability set implied by `role` when a peer omits explicit
    /// `capabilities` in `HelloPeer`.
    pub const fn for_role(role: ClientRole) -> Self {
        match role {
            ClientRole::Observer => Self::READ_ONLY,
            ClientRole::Controller => Self::CONTROLLER_ALL,
        }
    }

    /// Maximum capability ceiling permitted for `role`.
    ///
    /// An [`ClientRole::Observer`] connection may be granted `read_only`,
    /// `write_input`, and `fit_to_phone_resize`, but NEVER `full_control`.
    pub const fn ceiling_for_role(role: ClientRole) -> Self {
        match role {
            ClientRole::Observer => Self::MOBILE_INTERACTIVE,
            ClientRole::Controller => Self::CONTROLLER_ALL,
        }
    }

    /// Returns the intersection (logical AND) of `self` and `other`.
    pub const fn intersection(self, other: Self) -> Self {
        Self {
            read_only: self.read_only && other.read_only,
            write_input: self.write_input && other.write_input,
            fit_to_phone_resize: self.fit_to_phone_resize && other.fit_to_phone_resize,
            full_control: self.full_control && other.full_control,
        }
    }

    /// Returns the union (logical OR) of `self` and `other`.
    pub const fn union(self, other: Self) -> Self {
        Self {
            read_only: self.read_only || other.read_only,
            write_input: self.write_input || other.write_input,
            fit_to_phone_resize: self.fit_to_phone_resize || other.fit_to_phone_resize,
            full_control: self.full_control || other.full_control,
        }
    }

    /// Clamps `self` to the role ceiling for `role`, ensuring `read_only` stays
    /// enabled when any capability is granted.
    pub const fn clamp_for_role(self, role: ClientRole) -> Self {
        let clamped = self.intersection(Self::ceiling_for_role(role));
        Self {
            read_only: clamped.read_only
                || clamped.write_input
                || clamped.fit_to_phone_resize
                || clamped.full_control,
            ..clamped
        }
    }

    /// True if every capability enabled in `other` is also enabled in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (!other.read_only || self.read_only)
            && (!other.write_input || self.write_input)
            && (!other.fit_to_phone_resize || self.fit_to_phone_resize)
            && (!other.full_control || self.full_control)
    }

    /// True when PTY input writes are permitted.
    pub const fn can_write_input(self) -> bool {
        self.write_input || self.full_control
    }

    /// True when `FitToPhone` resize (or full resize) is permitted.
    pub const fn can_fit_to_phone_resize(self) -> bool {
        self.fit_to_phone_resize || self.full_control
    }

    /// True when full controller lifecycle operations (`Spawn`, `Kill`, `StopAll`, etc.) are permitted.
    pub const fn has_full_control(self) -> bool {
        self.full_control
    }

    /// Parses a comma-separated capability list from CLI flags (e.g.
    /// `"read_only,write_input,fit_to_phone_resize"`).
    pub fn parse_csv(raw: &str) -> Result<Self, String> {
        let mut caps = Self::NONE;
        let mut any = false;
        for token in raw.split(',') {
            let item = token.trim();
            if item.is_empty() {
                continue;
            }
            any = true;
            match item.to_ascii_lowercase().as_str() {
                "read_only" | "read" => caps.read_only = true,
                "write_input" | "write" => {
                    caps.read_only = true;
                    caps.write_input = true;
                }
                "fit_to_phone_resize" | "fit_to_phone" => {
                    caps.read_only = true;
                    caps.fit_to_phone_resize = true;
                }
                "full_control" | "controller" => {
                    caps = Self::CONTROLLER_ALL;
                }
                other => {
                    return Err(format!(
                        "unknown capability {other:?}; expected read_only, write_input, fit_to_phone_resize, or full_control"
                    ));
                }
            }
        }
        if !any {
            return Err("capability list must not be empty".to_string());
        }
        Ok(caps)
    }

    /// Formats enabled capabilities as a canonical comma-separated string for
    /// `--capabilities` CLI flags.
    pub fn to_csv(self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.read_only {
            parts.push("read_only");
        }
        if self.write_input {
            parts.push("write_input");
        }
        if self.fit_to_phone_resize {
            parts.push("fit_to_phone_resize");
        }
        if self.full_control {
            parts.push("full_control");
        }
        parts.join(",")
    }
}

/// Negotiates the highest mutually supported protocol version between a peer's
/// advertised range and the host's `[host_min, host_max]` range.
///
/// Backward-compatible with single-version peers: when `min_protocol` and
/// `max_protocol` are both `None`, the peer is treated as supporting only
/// `[peer_protocol, peer_protocol]`.
pub fn negotiate_protocol(
    peer_protocol: u32,
    min_protocol: Option<u32>,
    max_protocol: Option<u32>,
    host_min: u32,
    host_max: u32,
) -> Option<u32> {
    if host_min > host_max {
        return None;
    }
    let client_min = min_protocol.unwrap_or(peer_protocol);
    let client_max = max_protocol.unwrap_or(peer_protocol);
    if client_min > client_max {
        return None;
    }
    let low = client_min.max(host_min);
    let high = client_max.min(host_max);
    (low <= high).then_some(high)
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
    /// Multi-client peer handshake with explicit [`ClientRole`], optional
    /// protocol version range, and optional [`CapabilityFlags`]. Answered with
    /// [`Hello`].
    HelloPeer {
        /// Preferred wire protocol version.
        protocol: u32,
        /// Client build identifier.
        build: String,
        /// Requested connection role.
        #[serde(default)]
        role: ClientRole,
        /// Lowest protocol version the peer can speak (optional for v5 peers).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_protocol: Option<u32>,
        /// Highest protocol version the peer can speak (optional for v5 peers).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_protocol: Option<u32>,
        /// Requested capability mask (optional; defaults to `CapabilityFlags::for_role(role)`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<CapabilityFlags>,
    },
    /// Switches the current connection's role (`Controller` <-> `Observer`),
    /// bounded by the connection's negotiated capabilities.
    SetRole {
        /// Target role.
        role: ClientRole,
    },
    /// Frozen. A host with no sessions exits; one with sessions stays and
    /// says how many. Answered with [`Retired`].
    Retire,
    /// Spawns a new PTY session.
    Spawn {
        /// Spawn specification payload.
        request: S,
    },
    /// The payload is the bytes to type. `flags` carries bitflags such as
    /// [`AUTOMATIC_INPUT`] and is omitted on the wire when zero.
    Write {
        /// Target session identifier.
        session: String,
        /// Optional input bitflags (e.g. [`AUTOMATIC_INPUT`]).
        #[serde(default, skip_serializing_if = "is_zero_u32")]
        flags: u32,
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
    /// Attaches to `session` at `(rows, cols)`.
    Attach {
        /// Target session identifier.
        session: String,
        /// Viewport rows.
        rows: u16,
        /// Viewport columns.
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
    /// Subscribes this connection to coalesced [`HostFrame::TranscriptAdvanced`]
    /// push notifications for `session`. Answered with the session's current
    /// monotonic transcript offset. Protocol 7.
    SubscribeTranscript {
        /// Target session identifier.
        session: String,
    },
    /// Unsubscribes this connection from [`HostFrame::TranscriptAdvanced`]
    /// notifications for `session`. Protocol 7.
    UnsubscribeTranscript {
        /// Target session identifier.
        session: String,
    },
    /// Reads up to `max_bytes` of `session`'s transcript strictly after
    /// `from_offset` (or the newest `max_bytes` tail when `from_offset` is
    /// `None`), returning the updated monotonic cursor offset. When `redact`
    /// is true, secrets are masked in the host before bytes leave it.
    /// Protocol 7.
    TranscriptRange {
        /// Target session identifier.
        session: String,
        /// Monotonic byte offset to read strictly after.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_offset: Option<u64>,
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
    /// Coalesced push notification emitted to subscribed connections when
    /// `session`'s transcript advances on disk to monotonic byte `offset`.
    /// Protocol 7.
    TranscriptAdvanced {
        /// Source session identifier.
        session: String,
        /// Latest monotonic transcript byte offset.
        offset: u64,
    },
}

/// Answer to [`Request::Hello`] and [`Request::HelloPeer`].
///
/// For legacy [`Request::Hello`], `negotiated_protocol` and
/// `granted_capabilities` are `None` and omitted on the wire so the reply shape
/// remains strictly frozen across versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Protocol version spoken by the host (or negotiated for `HelloPeer`).
    pub protocol: u32,
    /// Host build identifier.
    pub build: String,
    /// Host process ID.
    pub pid: u32,
    /// Number of currently live sessions.
    pub sessions: usize,
    /// Negotiated protocol version (populated for `HelloPeer` replies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negotiated_protocol: Option<u32>,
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

/// Wire mode spoken on a stdio/SSH bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireFormat {
    /// Detect automatically after skipping any leading MOTD banner lines.
    #[default]
    Auto,
    /// Native 4-byte big-endian length-prefixed header + payload frames.
    Framed,
    /// Newline-delimited JSON envelopes (with optional `payload_b64` / `payload`).
    Ndjson,
}

/// NDJSON request line accepted on stdio bridges when speaking plain NDJSON mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NdjsonRequest<S = Value, M = Value> {
    /// Flattened request envelope (`id`, `op`, ...).
    #[serde(flatten)]
    pub envelope: Envelope<S, M>,
    /// Optional standard base64-encoded binary payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_b64: Option<String>,
    /// Optional UTF-8 text payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
}

/// NDJSON response/event line written when speaking plain NDJSON mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NdjsonHostFrame<L = Value, N = Value, E = Value> {
    /// Flattened host frame (`kind`, ...).
    #[serde(flatten)]
    pub frame: HostFrame<L, N, E>,
    /// Optional standard base64-encoded binary payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_b64: Option<String>,
}

/// Detected stdio wire mode plus the first already-read frame (if any).
#[derive(Debug, PartialEq, Eq)]
pub enum DetectedFirstFrame<S = Value, M = Value> {
    /// Clean EOF before any protocol frame arrived.
    Eof,
    /// Stream locked to length-prefixed binary frames; carries `(header, payload)`.
    Framed {
        /// Raw JSON header bytes.
        header: Vec<u8>,
        /// Raw binary payload bytes.
        payload: Vec<u8>,
        /// Number of leading MOTD/banner lines skipped.
        motd_lines_skipped: usize,
    },
    /// Stream locked to NDJSON; carries the first parsed envelope + payload.
    Ndjson {
        /// Parsed request envelope.
        envelope: Envelope<S, M>,
        /// Decoded payload bytes.
        payload: Vec<u8>,
        /// Number of leading MOTD/banner lines skipped.
        motd_lines_skipped: usize,
    },
}

/// Encodes one length-prefixed `waylode-ptyd` binary frame into a `Vec<u8>`:
/// `u32_be(header_len) || header_json || u32_be(payload_len) || payload`.
pub fn encode_frame<H: Serialize>(header: &H, payload: &[u8]) -> io::Result<Vec<u8>> {
    let header_bytes = serde_json::to_vec(header).map_err(io::Error::other)?;
    if header_bytes.is_empty() || header_bytes.len() > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a terminal host frame header of {} bytes is out of bounds",
                header_bytes.len()
            ),
        ));
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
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

/// Checks whether `prefix` begins with a valid `waylode-ptyd` length-prefixed
/// binary frame header (`4-byte BE len in 1..=MAX_HEADER_BYTES` followed by `{`).
pub fn is_framed_header_prefix(prefix: &[u8]) -> Option<usize> {
    if prefix.len() < 5 {
        return None;
    }
    let len = u32::from_be_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]) as usize;
    if (1..=MAX_HEADER_BYTES).contains(&len) && prefix[4] == b'{' {
        Some(len)
    } else {
        None
    }
}

/// Parses a single NDJSON line into an [`Envelope`] and raw payload bytes.
pub fn parse_ndjson_request_line<S, M>(line: &str) -> io::Result<(Envelope<S, M>, Vec<u8>)>
where
    S: for<'de> Deserialize<'de>,
    M: for<'de> Deserialize<'de>,
{
    let req: NdjsonRequest<S, M> = serde_json::from_str(line).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid NDJSON frame: {e}"),
        )
    })?;
    let payload = match (req.payload_b64, req.payload) {
        (Some(_), Some(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "NDJSON frame cannot specify both payload_b64 and payload",
            ));
        }
        (Some(b64), None) => base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("bad payload_b64: {e}"))
            })?,
        (None, Some(text)) => text.into_bytes(),
        (None, None) => Vec::new(),
    };
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("NDJSON payload {} exceeds bound", payload.len()),
        ));
    }
    Ok((req.envelope, payload))
}

/// Encodes a [`HostFrame`] and raw payload as one NDJSON line (terminated with `\n`).
pub fn write_ndjson_host_frame<L, N, E>(
    out: &mut impl Write,
    frame: HostFrame<L, N, E>,
    payload: &[u8],
) -> io::Result<()>
where
    L: Serialize,
    N: Serialize,
    E: Serialize,
{
    let payload_b64 = if payload.is_empty() {
        None
    } else {
        Some(base64::engine::general_purpose::STANDARD.encode(payload))
    };
    let wire = NdjsonHostFrame { frame, payload_b64 };
    let mut line = serde_json::to_vec(&wire).map_err(io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// Reads from `reader`, skipping any leading MOTD/banner lines (up to
/// [`MAX_MOTD_SKIP_LINES`] / [`MAX_MOTD_SKIP_BYTES`]), and detects whether the
/// peer speaks length-prefixed binary frames or NDJSON.
pub fn skip_motd_and_read_first<S, M>(
    reader: &mut impl BufRead,
    requested: WireFormat,
) -> io::Result<DetectedFirstFrame<S, M>>
where
    S: for<'de> Deserialize<'de>,
    M: for<'de> Deserialize<'de>,
{
    let mut skipped_bytes = 0usize;
    let mut skipped_lines = 0usize;
    let mut line_buf = Vec::new();

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(DetectedFirstFrame::Eof);
        }

        if requested != WireFormat::Ndjson && available[0] == 0x00 {
            let mut prefix = [0u8; 5];
            reader.read_exact(&mut prefix)?;
            let Some(header_len) = is_framed_header_prefix(&prefix) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream started with binary NUL byte but not a valid framed header",
                ));
            };
            let mut header = vec![0u8; header_len];
            header[0] = prefix[4];
            if header_len > 1 {
                reader.read_exact(&mut header[1..])?;
            }
            let mut plen = [0u8; 4];
            reader.read_exact(&mut plen)?;
            let payload_len = u32::from_be_bytes(plen) as usize;
            if payload_len > MAX_PAYLOAD_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("framed payload length {payload_len} exceeds bound"),
                ));
            }
            let mut payload = vec![0u8; payload_len];
            reader.read_exact(&mut payload)?;
            return Ok(DetectedFirstFrame::Framed {
                header,
                payload,
                motd_lines_skipped: skipped_lines,
            });
        }

        line_buf.clear();
        let n = read_bounded_line(reader, &mut line_buf, MAX_MOTD_SKIP_BYTES - skipped_bytes)?;
        if n == 0 {
            return Ok(DetectedFirstFrame::Eof);
        }
        if requested != WireFormat::Framed {
            if let Ok(text) = std::str::from_utf8(&line_buf) {
                let trimmed = text.trim();
                if trimmed.starts_with('{') {
                    if let Ok((envelope, payload)) = parse_ndjson_request_line::<S, M>(trimmed) {
                        return Ok(DetectedFirstFrame::Ndjson {
                            envelope,
                            payload,
                            motd_lines_skipped: skipped_lines,
                        });
                    }
                }
            }
        }

        skipped_bytes = skipped_bytes.saturating_add(n);
        skipped_lines = skipped_lines.saturating_add(1);
        if skipped_lines > MAX_MOTD_SKIP_LINES || skipped_bytes >= MAX_MOTD_SKIP_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "MOTD banner exceeded limit ({skipped_lines} lines / {skipped_bytes} bytes) without a valid waylode-ptyd frame"
                ),
            ));
        }
    }
}

/// Reads at most `limit` bytes up to and including `b'\n'`.
fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(total);
        }
        let newline_pos = buf.iter().position(|&b| b == b'\n');
        let take = match newline_pos {
            Some(pos) => pos + 1,
            None => buf.len(),
        };
        if total + take > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "line exceeded MOTD banner byte bound",
            ));
        }
        out.extend_from_slice(&buf[..take]);
        reader.consume(take);
        total += take;
        if newline_pos.is_some() {
            return Ok(total);
        }
    }
}

/// Well-known macOS & Linux install locations probed in order when `waylode-ptyd`
/// is not on the minimal non-interactive SSH `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`).
pub const DEFAULT_PTYD_PROBE_PATHS: &[&str] = &[
    "$HOME/.local/bin/waylode-ptyd",
    "/opt/homebrew/bin/waylode-ptyd",
    "/Applications/Waylode.app/Contents/MacOS/waylode-ptyd",
    "$HOME/Applications/Waylode.app/Contents/MacOS/waylode-ptyd",
];

/// Validates an optional `ptyd_path` hint so it cannot inject shell
/// metacharacters into a remote SSH `exec` command.
pub fn validate_ptyd_path_hint(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("ptyd_path hint must be 1..=512 characters".to_string());
    }
    if trimmed.contains("..") {
        return Err("ptyd_path hint must not contain '..' traversal segments".to_string());
    }
    let is_tilde = trimmed.starts_with("~/");
    let check_slice = if is_tilde { &trimmed[2..] } else { trimmed };
    if check_slice.is_empty() {
        return Err("ptyd_path hint after '~/' must not be empty".to_string());
    }
    if !trimmed.starts_with('/') && !is_tilde && trimmed.contains('/') {
        return Err(
            "ptyd_path hint must be absolute ('/...'), home-relative ('~/...'), or a bare binary name"
                .to_string(),
        );
    }
    for ch in check_slice.chars() {
        let allowed = ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ' ');
        if !allowed {
            return Err(format!(
                "ptyd_path hint contains forbidden character '{ch}'"
            ));
        }
    }
    Ok(trimmed.to_string())
}

fn format_posix_probe_entry(raw_path: &str) -> String {
    if let Some(rest) = raw_path.strip_prefix("~/") {
        format!("\"$HOME/{rest}\"")
    } else {
        format!("\"{raw_path}\"")
    }
}

/// Returns the bare `waylode-ptyd connect` SSH exec command for `role` and
/// optional explicit `capabilities`.
pub fn exec_command_for_capabilities(
    role: ClientRole,
    capabilities: Option<CapabilityFlags>,
) -> String {
    let role_arg = role.as_str();
    match capabilities {
        Some(caps) => {
            let csv = caps.clamp_for_role(role).to_csv();
            if csv.is_empty() {
                format!("waylode-ptyd connect --role {role_arg}")
            } else {
                format!("waylode-ptyd connect --role {role_arg} --capabilities {csv}")
            }
        }
        None => format!("waylode-ptyd connect --role {role_arg}"),
    }
}

/// Validates a remote `--dir` host directory path before interpolation into an
/// SSH `exec` command. Accepts absolute paths (`/...`) or home-relative paths
/// (`~/...`), rejecting traversal (`..`), empty strings, and shell metacharacters.
pub fn validate_remote_dir_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("remote --dir path must not be empty".to_string());
    }
    if trimmed.len() > 512 {
        return Err("remote --dir path exceeds 512 bytes".to_string());
    }
    if trimmed.contains("..") {
        return Err("remote --dir path must not contain '..' traversal segments".to_string());
    }
    let is_tilde = trimmed.starts_with("~/");
    let check_slice = if is_tilde { &trimmed[2..] } else { trimmed };
    if check_slice.is_empty() {
        return Err("remote --dir path after '~/' must not be empty".to_string());
    }
    if !trimmed.starts_with('/') && !is_tilde {
        return Err(
            "remote --dir path must be absolute ('/...') or home-relative ('~/...')".to_string(),
        );
    }
    for ch in check_slice.chars() {
        let allowed = ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ' ');
        if !allowed {
            return Err(format!(
                "remote --dir path contains forbidden character '{ch}'"
            ));
        }
    }
    Ok(trimmed.to_string())
}

/// Builds a POSIX `sh -c '...'` SSH `exec` command that probes common install
/// locations (plus an optional validated `ptyd_path` hint) before falling back
/// to `waylode-ptyd` on `PATH`. When `dir_path` is provided, forwards
/// `--dir <path>` to `waylode-ptyd connect`.
///
/// Contains zero inner single quotes so it executes safely under any login
/// shell (`sh`, `zsh`, `bash`, `fish`, `tcsh`).
pub fn exec_probe_command_for_capabilities(
    role: ClientRole,
    capabilities: Option<CapabilityFlags>,
    ptyd_path_hint: Option<&str>,
    dir_path: Option<&str>,
) -> Result<String, String> {
    let role_arg = role.as_str();
    let cap_suffix = match capabilities {
        Some(caps) => {
            let csv = caps.clamp_for_role(role).to_csv();
            if csv.is_empty() {
                String::new()
            } else {
                format!(" --capabilities {csv}")
            }
        }
        None => String::new(),
    };
    let dir_suffix = match dir_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_dir) => {
            let validated = validate_remote_dir_path(raw_dir)?;
            format!(" --dir {}", format_posix_probe_entry(&validated))
        }
        None => String::new(),
    };

    let mut candidates: Vec<String> = Vec::with_capacity(DEFAULT_PTYD_PROBE_PATHS.len() + 1);
    if let Some(hint) = ptyd_path_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let validated = validate_ptyd_path_hint(hint)?;
        candidates.push(format_posix_probe_entry(&validated));
    }
    for path in DEFAULT_PTYD_PROBE_PATHS {
        let formatted = format_posix_probe_entry(path);
        if !candidates.contains(&formatted) {
            candidates.push(formatted);
        }
    }

    Ok(format!(
        "sh -c 'for p in {}; do if [ -x \"$p\" ]; then exec \"$p\" connect --role {role_arg}{cap_suffix}{dir_suffix}; fi; done; exec waylode-ptyd connect --role {role_arg}{cap_suffix}{dir_suffix}'",
        candidates.join(" "),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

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
                    negotiated_protocol: None,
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
    fn hello_peer_backward_compatible_with_v5_and_supports_ranges_and_capabilities() {
        // Legacy v5 peer omits min_protocol, max_protocol, capabilities.
        let v5_json = serde_json::json!({
            "id": 1,
            "op": "hello_peer",
            "protocol": 5,
            "build": "mobile-0.1",
            "role": "observer"
        });
        let decoded: Envelope = serde_json::from_value(v5_json.clone()).unwrap();
        assert_eq!(
            decoded.request,
            Request::HelloPeer {
                protocol: 5,
                build: "mobile-0.1".into(),
                role: ClientRole::Observer,
                min_protocol: None,
                max_protocol: None,
                capabilities: None,
            }
        );
        assert_eq!(serde_json::to_value(&decoded).unwrap(), v5_json);

        // v6 peer advertises range + mobile capabilities.
        let v6 = Envelope::<Value, Value> {
            id: 2,
            request: Request::HelloPeer {
                protocol: PROTOCOL,
                build: "mobile-0.2".into(),
                role: ClientRole::Observer,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                capabilities: Some(CapabilityFlags::MOBILE_INTERACTIVE),
            },
        };
        let wire = serde_json::to_value(&v6).unwrap();
        assert_eq!(wire["min_protocol"], MIN_SUPPORTED_PROTOCOL);
        assert_eq!(wire["max_protocol"], PROTOCOL);
        assert_eq!(wire["capabilities"]["read_only"], true);
        assert_eq!(wire["capabilities"]["write_input"], true);
        assert_eq!(wire["capabilities"]["fit_to_phone_resize"], true);
        assert!(wire["capabilities"].get("full_control").is_none());
        assert_eq!(serde_json::from_value::<Envelope>(wire).unwrap(), v6);
    }

    #[test]
    fn protocol_negotiation_selects_highest_shared_version() {
        // v5 single-version client vs v5..=v7 daemon -> 5
        assert_eq!(
            negotiate_protocol(5, None, None, MIN_SUPPORTED_PROTOCOL, PROTOCOL),
            Some(5)
        );
        // v5..=v6 client vs v5..=v7 daemon -> 6
        assert_eq!(
            negotiate_protocol(6, Some(5), Some(6), MIN_SUPPORTED_PROTOCOL, PROTOCOL),
            Some(6)
        );
        // Future v5..=v8 client vs v5..=v7 daemon -> 7
        assert_eq!(
            negotiate_protocol(8, Some(5), Some(8), MIN_SUPPORTED_PROTOCOL, PROTOCOL),
            Some(7)
        );
        // Legacy v4 client vs v5..=v7 daemon -> None
        assert_eq!(
            negotiate_protocol(4, None, None, MIN_SUPPORTED_PROTOCOL, PROTOCOL),
            None
        );
        // Inverted range -> None
        assert_eq!(
            negotiate_protocol(6, Some(7), Some(5), MIN_SUPPORTED_PROTOCOL, PROTOCOL),
            None
        );
    }

    #[test]
    fn capability_flags_clamp_and_csv_round_trip() {
        let clamped = CapabilityFlags::CONTROLLER_ALL.clamp_for_role(ClientRole::Observer);
        assert_eq!(clamped, CapabilityFlags::MOBILE_INTERACTIVE);
        assert!(!clamped.has_full_control());
        assert!(clamped.can_write_input());
        assert!(clamped.can_fit_to_phone_resize());

        let csv = CapabilityFlags::MOBILE_INTERACTIVE.to_csv();
        assert_eq!(csv, "read_only,write_input,fit_to_phone_resize");
        assert_eq!(
            CapabilityFlags::parse_csv(&csv).unwrap(),
            CapabilityFlags::MOBILE_INTERACTIVE
        );
        assert!(CapabilityFlags::parse_csv("admin").is_err());
        assert!(CapabilityFlags::parse_csv("").is_err());
    }

    #[test]
    fn binary_and_ndjson_codecs_round_trip_with_motd_skip() {
        let env = Envelope::<Value, Value> {
            id: 7,
            request: Request::Write {
                session: "term-1".into(),
                flags: AUTOMATIC_INPUT,
            },
        };
        let encoded = encode_frame(&env, b"hello\n").unwrap();
        let (dec, payload, consumed): (Envelope, Vec<u8>, usize) =
            decode_frame(&encoded).unwrap().unwrap();
        assert_eq!(consumed, encoded.len());
        assert_eq!(dec, env);
        assert_eq!(payload, b"hello\n");

        let mut motd_wire = b"Welcome to host!\n".to_vec();
        motd_wire.extend_from_slice(&encoded);
        let mut reader = BufReader::new(Cursor::new(motd_wire));
        match skip_motd_and_read_first::<Value, Value>(&mut reader, WireFormat::Auto).unwrap() {
            DetectedFirstFrame::Framed {
                header,
                payload,
                motd_lines_skipped,
            } => {
                assert_eq!(motd_lines_skipped, 1);
                assert_eq!(decode::<Envelope>(&header).unwrap(), env);
                assert_eq!(payload, b"hello\n");
            }
            other => panic!("expected Framed, got {other:?}"),
        }
    }

    #[test]
    fn exec_probe_command_forwards_validated_dir_and_rejects_injection() {
        let cmd = exec_probe_command_for_capabilities(
            ClientRole::Controller,
            Some(CapabilityFlags::CONTROLLER_ALL),
            None,
            Some("/tmp/custom-ptyd"),
        )
        .unwrap();
        assert!(cmd.contains("--dir \"/tmp/custom-ptyd\""));
        // Must never contain inner single quotes beyond the outer `sh -c '...'` wrapper.
        assert_eq!(cmd.matches('\'').count(), 2);

        let tilde_cmd = exec_probe_command_for_capabilities(
            ClientRole::Observer,
            Some(CapabilityFlags::READ_ONLY),
            None,
            Some("~/.config/waylode/pty-host"),
        )
        .unwrap();
        assert!(tilde_cmd.contains("--dir \"$HOME/.config/waylode/pty-host\""));
        assert_eq!(tilde_cmd.matches('\'').count(), 2);

        for bad in [
            "relative/path",
            "/tmp/a;rm -rf /",
            "/tmp/$(whoami)",
            "/tmp/`id`",
            "/tmp/a'b",
            "/tmp/../etc",
            "~/",
        ] {
            assert!(
                exec_probe_command_for_capabilities(ClientRole::Controller, None, None, Some(bad),)
                    .is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }
}
