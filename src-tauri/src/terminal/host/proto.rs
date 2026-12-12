//! The frames the app and the terminal host exchange.
//!
//! A frame is a 4-byte big-endian header length, that many bytes of JSON (the
//! typed header), a 4-byte big-endian payload length, and that many raw bytes.
//! Output and keystrokes travel as the payload, never inside the JSON: the
//! webview hop stopped base64-encoding output (`sink.rs`), and this hop does
//! not start again.
//!
//! [`Request::Hello`] and [`Request::Retire`], and the reply to each, are the
//! only shapes frozen across protocol versions: they are what an app uses to
//! find out that a host speaks another version, and to ask an idle one to go.

use super::super::{
    supervision::SupervisionEvent, AgentSessionMeta, SpawnRequest, TerminalContext,
    TerminalExitPayload, TerminalListing, TerminalLossPayload, TerminalSpawned,
};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// What this build speaks. Bumped whenever a frame changes shape or meaning.
/// 3 added `Request::Transcript`; 4 added child-orchestration lineage,
/// `Telemetry`, `SetAgentMeta`, `OrchestrationSnapshot`, and `TranscriptTail::total_bytes`;
/// 5 added the `screen` notice channel (an agent dialog read off the screen)
/// and the prompt fields of `Telemetry`. A protocol-4 host never sends either,
/// so its sessions cannot say "waiting on you": it is another protocol's host.
/// 6 added `SpawnRequest.isolation` (`Option<IsolationSpawnSpec>`) for runtime
/// isolation postures (`Native` / `Contained` / `Container`).
/// 7 added `Request::SetProtected` and `WireEnded.kill_origin` so `waylode-ptyd`
/// enforces protection during detached idle-shell reaping and attributes reaped
/// exits durably across restarts.
/// 8 added optional `since_offset` on `Request::Attach`, monotonic `written`
/// byte offset on `HostFrame::Output`, and delta-replay metadata on attach
/// replies (`TerminalSpawned`).
/// 9 added multi-client `HelloPeer` / `SetRole` (`ClientRole`), observer
/// transcript progress subscriptions (`SubscribeTranscript` /
/// `UnsubscribeTranscript` / `HostFrame::TranscriptAdvanced`), and offset-based
/// redacted reads (`Request::TranscriptRange`).
/// 10 added `Request::RecordSupervisionEvent` and `Request::SupervisionReplay`
/// for the host-side bounded supervision replay buffer.
pub const PROTOCOL: u32 = 10;

/// Longest JSON header accepted. A spawn request (argv and environment are
/// bounded at 128 KiB each by `validate_pty_options`) is the largest a caller
/// can send, so the bound is generous and still bounded.
pub const MAX_HEADER_BYTES: usize = 512 * 1024;

/// Longest payload: one output message (`OUTPUT_CHUNK_BYTES`), one write's
/// worth of keystrokes (`MAX_PTY_INPUT_BYTES`), whichever is larger.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Connection role in multi-client `waylode-ptyd`.
///
/// - [`ClientRole::Controller`]: interactive desktop or primary controller; may
///   resize PTYs, spawn/kill sessions, and type into them.
/// - [`ClientRole::Observer`]: concurrent observer (e.g. mobile relay daemon or
///   read-only CLI watcher); subscribes to transcript progress and fetches
///   host-redacted ranges without stealing PTY dimensions or competing with a
///   connected desktop controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    #[default]
    Controller,
    Observer,
}

/// App → host. Every request gets exactly one reply.
///
/// `Spawn` is large (its request carries the isolation spec), but a request is
/// built once per call, serialized onto the socket and consumed, never stored,
/// so boxing it would only add an allocation per spawn and a deref at every
/// constructor and match arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request {
    /// Frozen. Answered with [`Hello`]. Introduces a [`ClientRole::Controller`] peer.
    Hello {
        protocol: u32,
        build: String,
    },
    /// Multi-client peer handshake with an explicit [`ClientRole`]. Answered
    /// with [`Hello`].
    HelloPeer {
        protocol: u32,
        build: String,
        #[serde(default)]
        role: ClientRole,
    },
    /// Switches the current connection's role (`Controller` <-> `Observer`).
    SetRole {
        role: ClientRole,
    },
    /// Frozen. A host with no sessions exits; one with sessions stays and
    /// says how many. Answered with [`Retired`].
    Retire,
    Spawn {
        request: SpawnRequest,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_offset: Option<u64>,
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
    /// Batched listening-ports probe for multiple sessions using one shared process snapshot.
    ListeningPortsBatch {
        sessions: Vec<String>,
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
    /// or finished, it never attaches. Answered with `terminal::TranscriptRead`.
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
    /// Subscribes this connection to coalesced [`HostFrame::TranscriptAdvanced`]
    /// push notifications for `session`. Answered with
    /// [`TranscriptSubscriptionAck`].
    SubscribeTranscript {
        session: String,
    },
    /// Unsubscribes this connection from [`HostFrame::TranscriptAdvanced`]
    /// notifications for `session`.
    UnsubscribeTranscript {
        session: String,
    },
    /// Reads up to `max_bytes` of `session`'s transcript strictly after
    /// `from_offset` (or the newest `max_bytes` tail when `from_offset` is
    /// `None`), returning [`TranscriptRangeRead`] with the updated monotonic
    /// cursor offset. When `redact` is true, secrets are masked in the host
    /// before bytes leave it.
    TranscriptRange {
        session: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_offset: Option<u64>,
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
    /// inside `gitpulse-ptyd` so a reconnecting app adopts it intact.
    SetAgentMeta {
        session: String,
        meta: AgentSessionMeta,
    },
    /// Returns orchestration lineage, session token hashes (RAM-only), telemetry,
    /// and `AgentSessionMeta` for live sessions held by `gitpulse-ptyd`.
    OrchestrationSnapshot,
    /// Syncs whether `session` is protected from automated reaping in the host.
    SetProtected {
        session: String,
        protected: bool,
    },
    /// Stores a redacted [`SupervisionEvent`] in the host's bounded per-session
    /// replay buffer so a desktop window connecting after headless MCP runs can
    /// hydrate active and recently completed child sessions.
    RecordSupervisionEvent {
        event: SupervisionEvent,
    },
    /// Returns buffered [`SupervisionEvent`]s with `seq > after_seq`, ordered by `seq`.
    SupervisionReplay {
        after_seq: u64,
    },
}

/// A request with the id its reply will carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// Host → app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame {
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
        /// Monotonic `Ring::written` byte counter after this chunk, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        written: Option<u64>,
    },
    /// `session` will send nothing more; its exit follows.
    End {
        session: String,
    },
    Loss {
        loss: TerminalLossPayload,
    },
    Notice {
        notice: WireNotice,
    },
    ScanDrops {
        dropped: u64,
    },
    Exit {
        ended: WireEnded,
    },
    /// Coalesced push notification that `session`'s saved transcript advanced
    /// to monotonic byte `offset`. Emitted only to peers subscribed via
    /// [`Request::SubscribeTranscript`].
    TranscriptAdvanced {
        session: String,
        offset: u64,
    },
}

/// Answer to [`Request::SubscribeTranscript`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSubscriptionAck {
    pub session: String,
    /// Current monotonic byte offset already recorded for `session`.
    pub offset: u64,
}

/// One offset-indexed slice of a session's transcript, returned inside
/// [`TranscriptRangeRead::Found`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptRangeChunk {
    /// Base64-encoded bytes (host-redacted when `redacted` is true).
    pub data_b64: String,
    /// Raw byte offset where this slice began (before redaction).
    pub from_offset: u64,
    /// Updated monotonic cursor offset to pass on the next
    /// [`Request::TranscriptRange`] call.
    pub next_offset: u64,
    /// Latest total monotonic byte offset currently recorded for this session.
    pub total_bytes: u64,
    /// True when the viewer must reset its screen before rendering `data_b64`
    /// (initial seed, or the requested offset fell behind segment rotation).
    pub reset: bool,
    /// True when older bytes before `from_offset` exist or were rotated off
    /// disk (used to trim a partial leading line on reset).
    pub truncated: bool,
    /// True when `data_b64` was host-redacted before leaving `waylode-ptyd`.
    pub redacted: bool,
    /// Whether the session is still live and recording.
    pub live: bool,
    /// Whether the transcript writer had flushed all queued bytes before reading.
    pub settled: bool,
    /// Recording failure reason or unclosed-session warning, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_error: Option<String>,
    /// Run ID recorded for this session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Answer to [`Request::TranscriptRange`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TranscriptRangeRead {
    Found(TranscriptRangeChunk),
    Missing,
    Unreadable { reason: String },
    Reused { reason: String },
    Unavailable { reason: String },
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
/// vocabularies (`event`, `channel`) as text, read back against them.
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
    ///
    /// That only holds while no sender sets it: today the host forwards only
    /// its own `SessionWatcher`'s notices, which never name a subagent, so a
    /// `Some` does not cross this socket. A host-side producer that starts
    /// setting it would make an app built before this field fail to parse the
    /// frame (`deny_unknown_fields`; the client logs and drops it), and so
    /// must bump `PROTOCOL` in the same change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// The channels a terminal's own output can raise a notice on: the scanner's,
/// `osc7501` for Herdr agent status coordination, `exit` for session end, and
/// `screen` for an agent dialog read off the screen (it reads as a hook report).
const TERMINAL_CHANNELS: [&str; 7] = [
    "bell",
    "osc9",
    "osc777",
    "osc99",
    "osc7501",
    "exit",
    crate::alerts::bridge::SCREEN_CHANNEL,
];

impl WireNotice {
    pub fn from_notice(notice: &crate::alerts::Notice) -> Self {
        Self {
            key: notice.key.clone(),
            label: notice.label.clone(),
            place: notice.place.clone(),
            event: notice.event.map(str::to_owned),
            detail: notice.detail.clone(),
            is_agent: notice.is_agent,
            channel: notice.channel.to_owned(),
            subject: notice.subject.clone(),
            subagent: notice.subagent,
            agent_id: notice.agent_id.clone(),
        }
    }

    /// The notice, when every closed field names something this build knows.
    /// A terminal notice is the only kind a host sends.
    pub fn into_notice(self) -> Result<crate::alerts::Notice, String> {
        let event = match self.event.as_deref() {
            None => None,
            Some(name) => Some(
                crate::alerts::bridge::event(name)
                    .ok_or_else(|| format!("the terminal host named an unknown event {name:?}"))?
                    .name,
            ),
        };
        let channel = TERMINAL_CHANNELS
            .into_iter()
            .find(|known| *known == self.channel)
            .ok_or_else(|| {
                format!(
                    "the terminal host named an unknown channel {:?}",
                    self.channel
                )
            })?;
        if self
            .agent_id
            .as_deref()
            .is_some_and(|id| !crate::alerts::bridge::valid_key(id))
        {
            return Err("the terminal host named a malformed agent id".to_owned());
        }
        Ok(crate::alerts::Notice {
            key: self.key,
            origin: if channel == crate::alerts::bridge::SCREEN_CHANNEL {
                crate::alerts::Origin::Hook
            } else {
                crate::alerts::Origin::Terminal
            },
            label: self.label,
            place: self.place,
            event,
            detail: self.detail,
            is_agent: self.is_agent,
            channel,
            subject: self.subject,
            subagent: self.subagent,
            agent_id: self.agent_id,
            fully_idle: None,
            provider_session_id: None,
        })
    }
}

/// `SessionEnded` as it crosses the socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireEnded {
    pub payload: TerminalExitPayload,
    pub ended_by_gitpulse: bool,
    pub program: String,
    pub cwd: String,
    /// The task run the session belonged to, so an exit the app hears about
    /// after a restart can still be filed under it.
    pub run_id: Option<String>,
    /// Origin set by the host when it closed the session itself (for example,
    /// [`crate::terminal::KillOrigin::IdleReaper`]). Left off the wire and
    /// receipt JSON when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_origin: Option<crate::terminal::KillOrigin>,
}

/// Answer to [`Request::Spawn`]: the session, and the identity of the process
/// it started, read in the host right after the fork while the child cannot
/// yet have been reaped (`process_birth`). The app records the start with it;
/// by the time the reply arrives the child may already be gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnReply {
    pub spawned: TerminalSpawned,
    pub process: Option<(u32, String)>,
    /// Why `process` could not be read, when it could not.
    pub process_error: Option<String>,
}

/// A session the host holds, as `list` reports it.
pub type Listing = TerminalListing;
/// What `attach` and `spawn` answer.
pub type Spawned = TerminalSpawned;
/// What `context` answers.
pub type Context = TerminalContext;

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
    fn a_frame_round_trips_with_its_raw_payload() {
        let mut wire = Vec::new();
        let envelope = Envelope {
            id: 7,
            request: Request::Write {
                session: "term-1-a".into(),
            },
        };
        write_frame(&mut wire, &envelope, b"\x1b[A\xff").unwrap();
        write_frame(
            &mut wire,
            &Envelope {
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
        assert!(read_frame(&mut input).unwrap().is_none(), "a clean end");
    }

    /// The two frames another version must still understand.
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
                request: Request::Retire
            })
            .unwrap(),
            serde_json::json!({"id": 2, "op": "retire"})
        );
        let reply = serde_json::to_value(HostFrame::Reply {
            id: 1,
            ok: Some(
                serde_json::to_value(Hello {
                    protocol: 9,
                    build: "b".into(),
                    pid: 4,
                    sessions: 2,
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
        // The app matches a retiring host's refusal by value (client.rs), so the text is wire.
        assert_eq!(
            crate::terminal::host::server::RETIRING,
            "This terminal host is retiring."
        );
    }

    /// The transcript read is new in protocol 3, so a host and an app of
    /// different protocols never exchange it: the socket they would meet on is
    /// named for the protocol.
    #[test]
    fn the_transcript_request_has_a_pinned_shape_and_lives_on_protocol_three() {
        assert_eq!(PROTOCOL, 10);
        assert_ne!(
            crate::terminal::host::socket_name(PROTOCOL),
            crate::terminal::host::socket_name(3)
        );
        let request = serde_json::to_value(Envelope {
            id: 9,
            request: Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 4096,
                redact: true,
                run_id: None,
            },
        })
        .unwrap();
        assert_eq!(
            request,
            serde_json::json!({"id": 9, "op": "transcript", "session": "term-1-a", "max_bytes": 4096, "redact": true})
        );
        // A run id rides the same request when the caller has the run, and is
        // left out when it has not, so a request without one is the request
        // protocol 3 always had.
        let named = serde_json::to_value(Envelope {
            id: 9,
            request: Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 4096,
                redact: false,
                run_id: Some("run-7".into()),
            },
        })
        .unwrap();
        assert_eq!(
            named,
            serde_json::json!({"id": 9, "op": "transcript", "session": "term-1-a", "max_bytes": 4096, "redact": false, "run_id": "run-7"})
        );
        assert_eq!(
            serde_json::from_value::<Envelope>(named).unwrap().request,
            Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 4096,
                redact: false,
                run_id: Some("run-7".into())
            }
        );
        // `redact` is optional on the wire: left out it is off.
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
                run_id: None
            }
        );
    }

    #[test]
    fn a_transcript_answer_names_which_of_its_states_it_is() {
        use crate::terminal::{TranscriptRead, TranscriptTail};
        for (answer, state) in [
            (TranscriptRead::Missing, "missing"),
            (
                TranscriptRead::Unreadable {
                    reason: "denied".into(),
                },
                "unreadable",
            ),
            (
                TranscriptRead::Unavailable {
                    reason: "in-process".into(),
                },
                "unavailable",
            ),
            (
                TranscriptRead::Reused {
                    reason: "a later session reused this id".into(),
                },
                "reused",
            ),
            (
                TranscriptRead::Found(TranscriptTail {
                    data_b64: "aGk=".into(),
                    bytes: 2,
                    retained: 2,
                    total_bytes: 2,
                    truncated: false,
                    rotated: false,
                    clipped: false,
                    gap_markers: 0,
                    unrecorded_bytes: 0,
                    redacted: false,
                    live: false,
                    settled: true,
                    recording_error: None,
                    run_id: Some("run-7".into()),
                }),
                "found",
            ),
        ] {
            let wire = serde_json::to_value(&answer).unwrap();
            assert_eq!(wire["state"], state);
            assert_eq!(
                serde_json::from_value::<TranscriptRead>(wire).unwrap(),
                answer
            );
        }
    }

    #[test]
    fn a_truncated_or_oversized_frame_is_an_error_not_a_frame() {
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &Envelope {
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
    fn a_notice_crosses_only_with_names_this_build_knows() {
        let notice = crate::alerts::Notice {
            key: "term-1-a".into(),
            origin: crate::alerts::Origin::Terminal,
            label: "Claude Code".into(),
            place: Some("repo".into()),
            event: Some("session_ended"),
            detail: Some("done".into()),
            is_agent: true,
            channel: "exit",
            subject: None,
            subagent: false,
            agent_id: None,
            fully_idle: None,
            provider_session_id: None,
        };
        let wire = WireNotice::from_notice(&notice);
        assert_eq!(wire.clone().into_notice().unwrap(), notice);
        let mut unknown = wire.clone();
        unknown.channel = "smoke-signal".into();
        assert!(unknown.into_notice().is_err());
        let mut unknown = wire;
        unknown.event = Some("not_an_event".into());
        assert!(unknown.into_notice().is_err());
    }

    /// The subagent's id survives the hop, stays off the wire when there is
    /// none (a peer that refuses unknown fields reads such a notice as it
    /// always did), and a malformed one is refused rather than carried on.
    #[test]
    fn a_subagent_id_crosses_the_socket_and_an_absent_one_leaves_no_trace() {
        let notice = crate::alerts::Notice {
            key: "term-1-a".into(),
            origin: crate::alerts::Origin::Terminal,
            label: "Claude Code".into(),
            place: None,
            event: Some("session_ended"),
            detail: None,
            is_agent: true,
            channel: "exit",
            subject: None,
            subagent: true,
            agent_id: Some("a1b2c3d4e5f6".into()),
            fully_idle: None,
            provider_session_id: None,
        };
        let wire = WireNotice::from_notice(&notice);
        let text = serde_json::to_string(&wire).unwrap();
        let back: WireNotice = serde_json::from_str(&text).unwrap();
        assert_eq!(back.into_notice().unwrap(), notice);

        let mut bare = wire.clone();
        bare.agent_id = None;
        let json = serde_json::to_value(&bare).unwrap();
        assert!(json.get("agent_id").is_none(), "{json}");
        let older: WireNotice = serde_json::from_value(json).unwrap();
        assert_eq!(older.agent_id, None);

        for bad in ["", "has space", "../x", &"x".repeat(97)] {
            let mut malformed = wire.clone();
            malformed.agent_id = Some(bad.into());
            assert!(malformed.into_notice().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn protocol_six_spawn_request_with_isolation_round_trips_and_omits_when_none() {
        use crate::isolation::policy::{
            ContainerRuntimeKind, EgressPolicy, IsolationPosture, IsolationSpawnSpec,
            ResourceLimits, SandboxOwner,
        };
        use crate::terminal::Place;

        let req_none = SpawnRequest {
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
        let wire_none = serde_json::to_value(Envelope {
            id: 1,
            request: Request::Spawn {
                request: req_none.clone(),
            },
        })
        .unwrap();
        assert!(wire_none["request"].get("isolation").is_none());
        let back_none: Envelope = serde_json::from_value(wire_none).unwrap();
        assert_eq!(back_none.request, Request::Spawn { request: req_none });

        let req_iso = SpawnRequest {
            session_id: "term-1-b".into(),
            place: Place::Task { cwd: "/tmp".into() },
            rows: 24,
            cols: 80,
            program: Some("grok".into()),
            args: None,
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: Some(IsolationSpawnSpec {
                posture: IsolationPosture::Contained,
                owner: SandboxOwner::WaylodeSeatbelt,
                runtime: ContainerRuntimeKind::Auto,
                egress: EgressPolicy::default(),
                limits: ResourceLimits::default(),
                repo_root: Some("/tmp".into()),
                git_common_dir: None,
                deny_read: vec!["~/.ssh".into()],
                deny_write: vec!["/tmp/.git/hooks".into()],
                allow_write: vec!["/tmp".into()],
                claude_settings_json: None,
                devcontainer_path: None,
                lane_id: Some("lane-1".into()),
                provider: Some("grok".into()),
                egress_proxy_addr: Some("127.0.0.1:4444".into()),
                degraded_reason: None,
                reject_degraded_isolation: false,
            }),
        };
        let wire_iso = serde_json::to_string(&Envelope {
            id: 2,
            request: Request::Spawn {
                request: req_iso.clone(),
            },
        })
        .unwrap();
        let back_iso: Envelope = serde_json::from_str(&wire_iso).unwrap();
        assert_eq!(back_iso.request, Request::Spawn { request: req_iso });
    }

    #[test]
    fn protocol_eight_attach_since_offset_and_output_written_round_trip() {
        assert_eq!(PROTOCOL, 10);

        // Request::Attach omits since_offset when None and carries it when Some.
        let attach_none = Envelope {
            id: 10,
            request: Request::Attach {
                session: "term-1-a".into(),
                rows: 24,
                cols: 80,
                since_offset: None,
            },
        };
        let wire_none = serde_json::to_value(&attach_none).unwrap();
        assert!(wire_none.get("since_offset").is_none());
        assert_eq!(
            serde_json::from_value::<Envelope>(wire_none).unwrap(),
            attach_none
        );

        let attach_some = Envelope {
            id: 11,
            request: Request::Attach {
                session: "term-1-a".into(),
                rows: 24,
                cols: 80,
                since_offset: Some(12345),
            },
        };
        let wire_some = serde_json::to_value(&attach_some).unwrap();
        assert_eq!(wire_some["since_offset"], 12345);
        assert_eq!(
            serde_json::from_value::<Envelope>(wire_some).unwrap(),
            attach_some
        );

        // HostFrame::Output omits written when None and carries it when Some.
        let out_none = HostFrame::Output {
            session: "term-1-a".into(),
            written: None,
        };
        let wire_out_none = serde_json::to_value(&out_none).unwrap();
        assert!(wire_out_none.get("written").is_none());
        assert_eq!(
            serde_json::from_value::<HostFrame>(wire_out_none).unwrap(),
            out_none
        );

        let out_some = HostFrame::Output {
            session: "term-1-a".into(),
            written: Some(98765),
        };
        let wire_out_some = serde_json::to_value(&out_some).unwrap();
        assert_eq!(wire_out_some["written"], 98765);
        assert_eq!(
            serde_json::from_value::<HostFrame>(wire_out_some).unwrap(),
            out_some
        );
    }
}
