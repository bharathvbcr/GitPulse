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
    AgentSessionMeta, SpawnRequest, TerminalContext, TerminalExitPayload, TerminalListing,
    TerminalLossPayload, TerminalSpawned,
};
use serde::{Deserialize, Serialize};

pub use waylode_ptyd_proto::{
    decode, decode_frame, encode_frame, negotiate_protocol, read_frame, write_frame,
    CapabilityFlags, ClientRole, Hello, Retired, AUTOMATIC_INPUT, MAX_HEADER_BYTES,
    MAX_PAYLOAD_BYTES, MIN_SUPPORTED_PROTOCOL, PROTOCOL,
};

/// App → host request parameterized with the daemon's concrete spawn and agent metadata types.
pub type Request = waylode_ptyd_proto::Request<Box<SpawnRequest>, AgentSessionMeta>;

/// A request with the id its reply will carry.
pub type Envelope = waylode_ptyd_proto::Envelope<Box<SpawnRequest>, AgentSessionMeta>;

/// Host → app frame parameterized with the daemon's concrete loss, notice, and exit types.
pub type HostFrame = waylode_ptyd_proto::HostFrame<TerminalLossPayload, WireNotice, WireEnded>;

/// Answer to [`Request::SubscribeTranscript`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSubscriptionAck {
    pub session: String,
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
                flags: 0,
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

    #[test]
    fn write_flags_and_client_role_round_trip_without_breaking_v4_defaults() {
        let human = serde_json::to_value(Envelope {
            id: 3,
            request: Request::Write {
                session: "term-1-a".into(),
                flags: 0,
            },
        })
        .unwrap();
        assert_eq!(
            human,
            serde_json::json!({"id": 3, "op": "write", "session": "term-1-a"})
        );
        let auto = serde_json::to_value(Envelope {
            id: 4,
            request: Request::Write {
                session: "term-1-a".into(),
                flags: AUTOMATIC_INPUT,
            },
        })
        .unwrap();
        assert_eq!(
            auto,
            serde_json::json!({"id": 4, "op": "write", "session": "term-1-a", "flags": AUTOMATIC_INPUT})
        );
        let decoded: Envelope = serde_json::from_value(auto).unwrap();
        assert_eq!(
            decoded.request,
            Request::Write {
                session: "term-1-a".into(),
                flags: AUTOMATIC_INPUT,
            }
        );

        let peer = serde_json::to_value(Envelope {
            id: 5,
            request: Request::HelloPeer {
                protocol: PROTOCOL,
                build: "1.0.0".into(),
                role: ClientRole::Observer,
                min_protocol: None,
                max_protocol: None,
                capabilities: None,
            },
        })
        .unwrap();
        assert_eq!(
            peer,
            serde_json::json!({"id": 5, "op": "hello_peer", "protocol": PROTOCOL, "build": "1.0.0", "role": "observer"})
        );
        assert_eq!(
            serde_json::from_value::<Envelope>(peer).unwrap().request,
            Request::HelloPeer {
                protocol: PROTOCOL,
                build: "1.0.0".into(),
                role: ClientRole::Observer,
                min_protocol: None,
                max_protocol: None,
                capabilities: None,
            }
        );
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
        assert_eq!(PROTOCOL, 7);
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
            secret_env: Vec::new(),
            isolation: None,
        };
        let wire_none = serde_json::to_value(Envelope {
            id: 1,
            request: Request::Spawn {
                request: Box::new(req_none.clone()),
            },
        })
        .unwrap();
        assert!(wire_none["request"].get("isolation").is_none());
        let back_none: Envelope = serde_json::from_value(wire_none).unwrap();
        assert_eq!(
            back_none.request,
            Request::Spawn {
                request: Box::new(req_none)
            }
        );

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
            secret_env: Vec::new(),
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
                require_enforced_allowlist: false,
                vm_confined: false,
            }),
        };
        let wire_iso = serde_json::to_string(&Envelope {
            id: 2,
            request: Request::Spawn {
                request: Box::new(req_iso.clone()),
            },
        })
        .unwrap();
        let back_iso: Envelope = serde_json::from_str(&wire_iso).unwrap();
        assert_eq!(
            back_iso.request,
            Request::Spawn {
                request: Box::new(req_iso)
            }
        );
    }
}
