//! Wire framing and protocol definitions exchanged between Waylode clients and
//! `waylode-ptyd` (the terminal host).
//!
//! A frame is a 4-byte big-endian header length, that many bytes of JSON (the
//! typed header), a 4-byte big-endian payload length, and that many raw bytes.
//! Output and keystrokes travel as the raw payload, never inside the JSON.
//!
//! [`Request::Hello`] and [`Request::Retire`], and their replies ([`Hello`] and
//! [`Retired`]), are the only shapes frozen across protocol versions: they are
//! what a client uses to detect a protocol mismatch and ask an idle host to
//! retire.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// What this build speaks. Bumped whenever a frame changes shape or meaning.
///
/// - 3 added `Request::Transcript`.
/// - 4 added child-orchestration lineage, `Telemetry`, `SetAgentMeta`,
///   `OrchestrationSnapshot`, and `TranscriptTail::total_bytes`.
/// - 5 added the `screen` notice channel and prompt fields of `Telemetry`.
/// - 6 added `SpawnRequest.isolation` (`Option<IsolationSpawnSpec>`) for
///   runtime isolation postures (`Native` / `Contained` / `Container`).
pub const PROTOCOL: u32 = 6;

/// Longest JSON header accepted. A spawn request (argv and environment are
/// bounded at 128 KiB each by `validate_pty_options`) is the largest a caller
/// can send, so the bound is generous and still bounded.
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Longest payload: one output message (`OUTPUT_CHUNK_BYTES`), one write's
/// worth of keystrokes (`MAX_PTY_INPUT_BYTES`), whichever is larger.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// The socket a host of `protocol` listens on. Versioned, so a client never
/// speaks to a host of another protocol by accident.
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// The one-owner lock a host of `protocol` holds.
pub fn lock_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.lock")
}

/// The protocol a socket name in the host directory is for.
pub fn socket_protocol(name: &str) -> Option<u32> {
    name.strip_prefix("ptyd-v")?
        .strip_suffix(".sock")?
        .parse()
        .ok()
}

/// Client -> host. Every request gets exactly one reply.
///
/// Parameterized by `S` (the spawn request payload) and `M` (the agent session
/// metadata payload) so both `waylode_lib` (with rich internal types) and
/// lightweight standalone clients (with DTOs or `serde_json::Value`) share one
/// canonical wire definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request<S = serde_json::Value, M = serde_json::Value> {
    /// Frozen. Answered with [`Hello`].
    Hello {
        protocol: u32,
        build: String,
    },
    /// Frozen. A host with no sessions exits; one with sessions stays and
    /// says how many. Answered with [`Retired`].
    Retire,
    Spawn {
        request: S,
    },
    /// The payload is the bytes to type.
    Write {
        session: String,
    },
    Resize {
        session: String,
        rows: u16,
        cols: u16,
    },
    /// The view painted `bytes` of `session`'s output. Answered inline, with
    /// the window's refusal when it owes nothing that large.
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
    AttachTracked {
        run_id: String,
        rows: u16,
        cols: u16,
    },
    Kill {
        session: String,
    },
    /// Every session, closed as a quit that chose to stop them closes them.
    StopAll,
    List,
    Context {
        session: String,
    },
    /// Lightweight foreground process probe (skipping `all_pids()` session-member scans).
    Foreground {
        session: String,
    },
    ListeningPorts {
        session: String,
    },
    Background {
        sessions: Vec<String>,
    },
    Limit {
        limit: usize,
    },
    Stall {
        ms: u64,
    },
    /// Exits recorded and not yet forgotten: sessions that ended while no
    /// app was there to hear it, or before it processed what it heard.
    Receipts,
    /// The app has recorded this session's exit; its receipt can go.
    Forget {
        session: String,
    },
    Wakeups {
        session: String,
    },
    Size {
        session: String,
    },
    Hold {
        session: String,
    },
    Release {
        session: String,
    },
    /// The newest `max_bytes` of the session's saved output, read-only: live
    /// or finished, it never attaches. Answered with `TranscriptRead`.
    /// `redact` masks secrets in the host before the bytes leave it. `run_id`,
    /// when sent, asks for that run's output only: an id a later session
    /// reused is answered as such, not read as the run's. Left out on the wire
    /// when absent, and optional when received, so protocol 3 is unchanged.
    Transcript {
        session: String,
        max_bytes: usize,
        #[serde(default)]
        redact: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Current OSC 7 / 133 / 7501 + loopback readiness snapshot for `session`.
    Telemetry {
        session: String,
    },
    /// Persists `SessionStart` metadata (`agent`, `conversation_id`, `artifact_dir`)
    /// inside `waylode-ptyd` so a reconnecting app adopts it intact.
    SetAgentMeta {
        session: String,
        meta: M,
    },
    /// Returns orchestration lineage, session token hashes (RAM-only), telemetry,
    /// and `AgentSessionMeta` for live sessions held by `waylode-ptyd`.
    OrchestrationSnapshot,
}

/// A request with the id its reply will carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<S = serde_json::Value, M = serde_json::Value> {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request<S, M>,
}

/// Host -> client.
///
/// Parameterized by `L` (the loss payload) and `E` (the exit payload inside
/// [`WireEnded`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame<L = serde_json::Value, E = serde_json::Value> {
    /// The answer to request `id`: `ok` or `error`, never both.
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The payload is output for `session`'s current view.
    Output {
        session: String,
    },
    /// `session` will send nothing more; its exit follows.
    End {
        session: String,
    },
    Loss {
        loss: L,
    },
    Notice {
        notice: WireNotice,
    },
    ScanDrops {
        dropped: u64,
    },
    Exit {
        ended: WireEnded<E>,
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

/// A notice as it crosses the socket: `alerts::Notice` with its two closed
/// vocabularies (`event`, `channel`) carried as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireNotice {
    pub key: String,
    pub label: String,
    pub place: Option<String>,
    pub event: Option<String>,
    pub detail: Option<String>,
    pub is_agent: bool,
    pub channel: String,
    pub subject: Option<String>,
    pub subagent: bool,
    /// Which subagent, when one was named. Left off the wire when absent, so a
    /// peer that predates it (and refuses unknown fields) reads every notice
    /// that does not carry one exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// `SessionEnded` as it crosses the socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireEnded<E = serde_json::Value> {
    pub payload: E,
    pub ended_by_gitpulse: bool,
    pub program: String,
    pub cwd: String,
    /// The task run the session belonged to, so an exit the app hears about
    /// after a restart can still be filed under it.
    pub run_id: Option<String>,
}

/// Answer to [`Request::Spawn`]: the session, and the identity of the process
/// it started, read in the host right after the fork while the child cannot
/// yet have been reaped (`process_birth`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnReply<T = serde_json::Value> {
    pub spawned: T,
    pub process: Option<(u32, String)>,
    /// Why `process` could not be read, when it could not.
    pub process_error: Option<String>,
}

/// Writes one frame in a single `write_all`, so frames written by different
/// threads under one lock never interleave.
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
                "a terminal host frame of {} + {} bytes is over its bound",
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

/// Decodes a frame's header as `T`.
pub fn decode<T: for<'de> Deserialize<'de>>(header: &[u8]) -> io::Result<T> {
    serde_json::from_slice(header)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_six_and_socket_names_match() {
        assert_eq!(PROTOCOL, 6);
        assert_eq!(socket_name(PROTOCOL), "ptyd-v6.sock");
        assert_eq!(lock_name(PROTOCOL), "ptyd-v6.lock");
        assert_eq!(socket_protocol("ptyd-v6.sock"), Some(6));
        assert_eq!(socket_protocol("ptyd-v6.lock"), None);
        assert_eq!(socket_protocol("ptyd-v.sock"), None);
    }

    #[test]
    fn frame_round_trips_with_raw_payload() {
        let mut wire = Vec::new();
        let envelope: Envelope = Envelope {
            id: 7,
            request: Request::Write {
                session: "term-1-a".into(),
            },
        };
        write_frame(&mut wire, &envelope, b"\x1b[A\xff").unwrap();
        write_frame(
            &mut wire,
            &Envelope::<serde_json::Value, serde_json::Value> {
                id: 8,
                request: Request::List,
            },
            b"",
        )
        .unwrap();

        let mut input = wire.as_slice();
        let (header, payload) = read_frame(&mut input).unwrap().unwrap();
        assert_eq!(decode::<Envelope>(&header).unwrap(), envelope);
        assert_eq!(payload, b"\x1b[A\xff");

        let (header, payload) = read_frame(&mut input).unwrap().unwrap();
        assert_eq!(decode::<Envelope>(&header).unwrap().request, Request::List);
        assert!(payload.is_empty());
        assert!(read_frame(&mut input).unwrap().is_none());
    }

    #[test]
    fn hello_and_retire_keep_frozen_wire_shapes() {
        let hello = serde_json::to_value(Envelope::<serde_json::Value, serde_json::Value> {
            id: 1,
            request: Request::Hello {
                protocol: PROTOCOL,
                build: "0.2.0-beta.2".into(),
            },
        })
        .unwrap();
        assert_eq!(
            hello,
            serde_json::json!({"id": 1, "op": "hello", "protocol": 6, "build": "0.2.0-beta.2"})
        );

        let retire = serde_json::to_value(Envelope::<serde_json::Value, serde_json::Value> {
            id: 2,
            request: Request::Retire,
        })
        .unwrap();
        assert_eq!(retire, serde_json::json!({"id": 2, "op": "retire"}));

        let reply =
            serde_json::to_value(HostFrame::<serde_json::Value, serde_json::Value>::Reply {
                id: 1,
                ok: Some(
                    serde_json::to_value(Hello {
                        protocol: 6,
                        build: "b".into(),
                        pid: 42,
                        sessions: 1,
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
                "ok": {"protocol": 6, "build": "b", "pid": 42, "sessions": 1}
            })
        );
    }

    #[test]
    fn truncated_and_oversized_frames_are_rejected() {
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &Envelope::<serde_json::Value, serde_json::Value> {
                id: 1,
                request: Request::List,
            },
            b"xyz",
        )
        .unwrap();
        for cut in 1..wire.len() {
            let mut input = &wire[..cut];
            assert!(read_frame(&mut input).is_err(), "cut at {cut}");
        }
        let mut huge = Vec::new();
        huge.extend_from_slice(&((MAX_HEADER_BYTES + 1) as u32).to_be_bytes());
        assert!(read_frame(&mut huge.as_slice()).is_err());
        let zero = 0u32.to_be_bytes();
        assert!(read_frame(&mut zero.as_slice()).is_err());
        assert!(write_frame(&mut Vec::new(), &1, &vec![0; MAX_PAYLOAD_BYTES + 1]).is_err());
    }

    #[test]
    fn transcript_request_defaults_optional_fields() {
        let bare: Envelope = serde_json::from_value(
            serde_json::json!({"id": 1, "op": "transcript", "session": "term-1-a", "max_bytes": 10}),
        )
        .unwrap();
        assert_eq!(
            bare.request,
            Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 10,
                redact: false,
                run_id: None,
            }
        );
    }
}
