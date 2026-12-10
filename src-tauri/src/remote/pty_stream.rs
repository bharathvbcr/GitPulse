//! Event-driven read-only terminal output for paired remote devices.
//!
//! Replaces the 2-second transcript polling loop and `\x1bc` anchor-diff
//! resets with live host-redacted chunks delivered from `waylode-ptyd`'s
//! [`ClientRole::Observer`](crate::terminal::host::proto::ClientRole::Observer)
//! connection after seeding each new watch once from the host-redacted
//! snapshot.
//!
//! # Rules
//!
//! * A watch is a lease of [`LEASE_MS`] the device renews by sending the watch
//!   again. At most [`MAX_WATCHES_PER_DEVICE`] per device. Unknown terminals
//!   are refused. A device's watches end with its Noise session.
//! * Output is always host-redacted: both initial snapshots ([`tail_from_read`])
//!   and live observer chunks ([`PtyStreams::push_live_chunk`], [`ObserverStream`])
//!   fail closed if not explicitly marked redacted by the host.
//! * After the initial seed (which opens with [`RESET`] so the remote screen
//!   starts clean), live chunks append directly with monotonic `chunk_seq` and
//!   never emit spurious `\x1bc` resets.
//! * The stream is read-only and grants nothing; input keeps its own gate.
//! * Audit events name device and terminal only, never bytes.

use crate::terminal::TranscriptRead;
use base64::Engine as _;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(unix)]
use crate::remote::ptyd_handoff::connect_redacted_observer;
#[cfg(unix)]
use crate::terminal::host::proto::{self, Envelope, Hello, HostFrame, Request};
#[cfg(unix)]
use std::collections::VecDeque;
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

/// A watch ends this long after its last start/renew.
pub(crate) const LEASE_MS: i64 = 60_000;
/// Most terminals one device may watch at once.
pub(crate) const MAX_WATCHES_PER_DEVICE: usize = 4;
/// Default ceiling for a transcript-seeded snapshot.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const TAIL_BYTES: usize = 64 * 1024;
/// Raw bytes per `PtyOutput`. The 16 KiB `FrameClass::Pty` ceiling applies to
/// the encrypted JSON event, in which the bytes are base64 (4/3 larger), so a
/// raw chunk must stay well under 12 KiB.
pub(crate) const CHUNK_RAW_BYTES: usize = 8 * 1024;
/// `ESC c` (RIS): a full terminal reset, scrollback included. Used ONLY on the
/// initial seed of a new watch so the remote screen starts cleanly.
pub(crate) const RESET: &[u8] = b"\x1bc";
/// How far into a clipped snapshot to look for the first line break to start at.
const HEAD_TRIM_WINDOW: usize = 4 * 1024;

/// Initial host-redacted snapshot used to seed a newly started watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyTail {
    /// Host-redacted output, oldest byte first.
    pub bytes: Vec<u8>,
    /// Older output exists that `bytes` does not carry.
    pub truncated: bool,
}

/// Decodes a [`TranscriptRead`] into a [`PtyTail`], failing closed if the host
/// did not mark the tail redacted.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn tail_from_read(read: TranscriptRead) -> Result<PtyTail, String> {
    match read {
        TranscriptRead::Found(tail) => {
            if !tail.redacted {
                return Err("transcript tail was not redacted; not sent".into());
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(tail.data_b64.as_bytes())
                .map_err(|e| format!("transcript tail is not base64: {e}"))?;
            Ok(PtyTail {
                bytes,
                truncated: tail.truncated,
            })
        }
        TranscriptRead::Missing => Err("no transcript recorded for this terminal".into()),
        TranscriptRead::Unreadable { reason }
        | TranscriptRead::Reused { reason }
        | TranscriptRead::Unavailable { reason } => Err(reason),
    }
}

/// What a start/stop request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchOutcome {
    Started,
    Renewed,
    Stopped,
    /// A stop for a terminal that was not being watched.
    NotWatched,
    /// Not in the terminal list this device was sent.
    UnknownSession,
    /// The device already watches [`MAX_WATCHES_PER_DEVICE`] other terminals.
    OverLimit,
}

/// Something worth a log line. Never carries output bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditEvent {
    pub device: String,
    pub session: String,
    pub what: &'static str,
}

/// One `PtyOutput` to seal and send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Emission {
    pub device: String,
    pub session_key: String,
    pub chunk_seq: u64,
    pub data: Vec<u8>,
}

fn seed_payload(snapshot: &PtyTail) -> Vec<u8> {
    let mut start = 0;
    if snapshot.truncated {
        let window = &snapshot.bytes[..snapshot.bytes.len().min(HEAD_TRIM_WINDOW)];
        if let Some(nl) = window.iter().position(|b| *b == b'\n') {
            start = nl + 1;
        }
    }
    let mut out = Vec::with_capacity(RESET.len() + snapshot.bytes.len() - start);
    out.extend_from_slice(RESET);
    out.extend_from_slice(&snapshot.bytes[start..]);
    out
}

#[derive(Debug)]
struct Watch {
    expires_ms: i64,
    /// Whether the initial snapshot has been sent for this watch.
    seeded: bool,
    /// Next `chunk_seq` for this (device, terminal).
    next_seq: u64,
}

/// Every device's watches for one tunnel connection.
#[derive(Debug, Default)]
pub(crate) struct PtyStreams {
    watches: BTreeMap<(String, String), Watch>,
}

fn event(device: &str, session: &str, what: &'static str) -> AuditEvent {
    AuditEvent {
        device: device.to_owned(),
        session: session.to_owned(),
        what,
    }
}

impl PtyStreams {
    pub(crate) fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.watches.len()
    }

    /// Returns the set of terminal session IDs currently watched by at least
    /// one device.
    pub(crate) fn watched_sessions(&self) -> BTreeSet<String> {
        self.watches.keys().map(|(_, s)| s.clone()).collect()
    }

    /// Starts, renews or ends one watch. `known` is whether `session` is in
    /// the terminal list this device was sent.
    pub(crate) fn watch(
        &mut self,
        device: &str,
        session: &str,
        on: bool,
        known: bool,
        now_ms: i64,
    ) -> WatchOutcome {
        let key = (device.to_owned(), session.to_owned());
        if !on {
            return if self.watches.remove(&key).is_some() {
                WatchOutcome::Stopped
            } else {
                WatchOutcome::NotWatched
            };
        }
        if !known {
            return WatchOutcome::UnknownSession;
        }
        let expires_ms = now_ms.saturating_add(LEASE_MS);
        if let Some(existing) = self.watches.get_mut(&key) {
            existing.expires_ms = expires_ms;
            return WatchOutcome::Renewed;
        }
        let held = self.watches.keys().filter(|(d, _)| d == device).count();
        if held >= MAX_WATCHES_PER_DEVICE {
            return WatchOutcome::OverLimit;
        }
        self.watches.insert(
            key,
            Watch {
                expires_ms,
                seeded: false,
                next_seq: 1,
            },
        );
        WatchOutcome::Started
    }

    /// Ends watches whose lease has run out.
    pub(crate) fn expire(&mut self, now_ms: i64) -> Vec<AuditEvent> {
        self.remove_where("expired", |_, w| w.expires_ms <= now_ms)
    }

    /// Ends every watch of a device whose Noise session is gone.
    pub(crate) fn retain_devices(&mut self, live: &[String]) -> Vec<AuditEvent> {
        self.remove_where("device_gone", |(device, _), _| !live.contains(device))
    }

    /// Ends every watch of one device after a Noise rehandshake so the next
    /// watch starts fresh with a seed.
    pub(crate) fn drop_device(&mut self, device: &str) -> Vec<AuditEvent> {
        self.remove_where("rehandshake", |(d, _), _| d == device)
    }

    /// Ends watches on terminals that are no longer in the terminal list.
    pub(crate) fn retain_sessions(&mut self, live: &BTreeSet<&str>) -> Vec<AuditEvent> {
        self.remove_where("session_gone", |(_, session), _| {
            !live.contains(session.as_str())
        })
    }

    fn remove_where(
        &mut self,
        what: &'static str,
        mut doomed: impl FnMut(&(String, String), &Watch) -> bool,
    ) -> Vec<AuditEvent> {
        let gone: Vec<(String, String)> = self
            .watches
            .iter()
            .filter(|(k, w)| doomed(k, w))
            .map(|(k, _)| k.clone())
            .collect();
        gone.into_iter()
            .map(|key| {
                self.watches.remove(&key);
                event(&key.0, &key.1, what)
            })
            .collect()
    }

    /// Seeds a newly started watch once from a host-redacted snapshot.
    ///
    /// Subsequent live output for this watch is delivered via
    /// [`Self::push_live_chunk`] with no `\x1bc` resets. Calling `seed_device`
    /// on an already-seeded watch is a no-op.
    pub(crate) fn seed_device(
        &mut self,
        device: &str,
        session: &str,
        snapshot: &PtyTail,
    ) -> Vec<Emission> {
        let key = (device.to_owned(), session.to_owned());
        let Some(watch) = self.watches.get_mut(&key) else {
            return Vec::new();
        };
        if watch.seeded {
            return Vec::new();
        }
        watch.seeded = true;
        let payload = seed_payload(snapshot);
        emit_chunks(device, session, watch, &payload)
    }

    /// Convenience wrapper that validates a [`TranscriptRead`] is redacted
    /// before seeding the watch.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn seed_from_read(
        &mut self,
        device: &str,
        session: &str,
        read: TranscriptRead,
    ) -> Result<Vec<Emission>, String> {
        let tail = tail_from_read(read)?;
        Ok(self.seed_device(device, session, &tail))
    }

    /// Fans out one live host-redacted output chunk from `waylode-ptyd`'s
    /// observer connection to every seeded device watching `session`.
    ///
    /// Fails closed if `redacted` is `false`. Never emits `\x1bc` resets.
    pub(crate) fn push_live_chunk(
        &mut self,
        session: &str,
        chunk: &[u8],
        redacted: bool,
    ) -> Result<Vec<Emission>, String> {
        if !redacted {
            return Err("live PTY output chunk was not redacted; not sent".into());
        }
        if chunk.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for ((device, s), watch) in self.watches.iter_mut() {
            if s != session || !watch.seeded {
                continue;
            }
            out.extend(emit_chunks(device, session, watch, chunk));
        }
        Ok(out)
    }
}

fn emit_chunks(device: &str, session: &str, watch: &mut Watch, payload: &[u8]) -> Vec<Emission> {
    let mut out = Vec::new();
    for chunk in payload.chunks(CHUNK_RAW_BYTES) {
        out.push(Emission {
            device: device.to_owned(),
            session_key: session.to_owned(),
            chunk_seq: watch.next_seq,
            data: chunk.to_vec(),
        });
        watch.next_seq += 1;
    }
    out
}

/// Event delivered by [`ObserverStream`] from a `waylode-ptyd` observer link.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObserverEvent {
    Output {
        session: String,
        data: Vec<u8>,
        redacted: bool,
    },
    End {
        session: String,
    },
}

/// Event-driven `waylode-ptyd` observer client for `wayloded --relay`.
///
/// Connects with `ClientRole::Observer` and `redact = true`, attaches to
/// watched sessions to receive the host-redacted ring snapshot ordered ahead of
/// the attach reply, and then streams live host-redacted chunks as they arrive
/// without polling.
#[cfg(unix)]
pub struct ObserverStream {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    pending: VecDeque<ObserverEvent>,
}

#[cfg(unix)]
impl ObserverStream {
    pub fn connect(
        socket_path: &Path,
        build_version: &str,
        timeout: Duration,
    ) -> Result<(Self, Hello), String> {
        let conn = connect_redacted_observer(socket_path, build_version, timeout)?;
        let reader = BufReader::new(
            conn.stream
                .try_clone()
                .map_err(|e| format!("clone observer stream: {e}"))?,
        );
        Ok((
            Self {
                stream: conn.stream,
                reader,
                next_id: 2,
                pending: VecDeque::new(),
            },
            conn.hello,
        ))
    }

    /// Attaches to `session` on the observer connection and collects the
    /// host-redacted ring snapshot ordered ahead of the attach reply.
    ///
    /// Fails closed if any output frame is not marked redacted by the host.
    pub fn attach(&mut self, session: &str, timeout: Duration) -> Result<PtyTail, String> {
        let req_id = self.next_id;
        self.next_id += 1;
        let _ = self.stream.set_write_timeout(Some(timeout));
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
        proto::write_frame(
            &mut self.stream,
            &Envelope {
                id: req_id,
                request: Request::Attach {
                    session: session.to_string(),
                    cols: 0,
                    rows: 0,
                },
            },
            &[],
        )
        .map_err(|e| format!("write observer attach frame: {e}"))?;

        let mut snapshot = Vec::new();
        loop {
            let Some((header, payload)) = proto::read_frame(&mut self.reader)
                .map_err(|e| format!("read observer attach frame: {e}"))?
            else {
                return Err("waylode-ptyd observer closed during attach".into());
            };
            let frame: HostFrame =
                proto::decode(&header).map_err(|e| format!("decode observer attach frame: {e}"))?;
            match frame {
                HostFrame::Output {
                    session: s,
                    redacted,
                } => {
                    if !redacted {
                        return Err(
                            "waylode-ptyd sent unredacted output to redacted observer; refusing"
                                .into(),
                        );
                    }
                    if s == session {
                        snapshot.extend_from_slice(&payload);
                    } else {
                        self.pending.push_back(ObserverEvent::Output {
                            session: s,
                            data: payload,
                            redacted,
                        });
                    }
                }
                HostFrame::End { session: s } => {
                    self.pending.push_back(ObserverEvent::End { session: s });
                }
                HostFrame::Reply {
                    id,
                    ok: Some(_),
                    error: None,
                } if id == req_id => {
                    let truncated = snapshot.len() >= TAIL_BYTES;
                    return Ok(PtyTail {
                        bytes: snapshot,
                        truncated,
                    });
                }
                HostFrame::Reply {
                    id,
                    error: Some(reason),
                    ..
                } if id == req_id => return Err(reason),
                HostFrame::Reply { .. }
                | HostFrame::Loss { .. }
                | HostFrame::Notice { .. }
                | HostFrame::ScanDrops { .. }
                | HostFrame::Exit { .. } => {}
            }
        }
    }

    /// Detaches the observer subscription for `session`.
    pub fn detach(&mut self, session: &str, timeout: Duration) -> Result<(), String> {
        let req_id = self.next_id;
        self.next_id += 1;
        let _ = self.stream.set_write_timeout(Some(timeout));
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
        proto::write_frame(
            &mut self.stream,
            &Envelope {
                id: req_id,
                request: Request::Detach {
                    session: session.to_string(),
                },
            },
            &[],
        )
        .map_err(|e| format!("write observer detach frame: {e}"))?;

        loop {
            let Some((header, payload)) = proto::read_frame(&mut self.reader)
                .map_err(|e| format!("read observer detach reply: {e}"))?
            else {
                return Err("waylode-ptyd observer closed during detach".into());
            };
            let frame: HostFrame =
                proto::decode(&header).map_err(|e| format!("decode observer detach frame: {e}"))?;
            match frame {
                HostFrame::Output {
                    session: s,
                    redacted,
                } => {
                    if !redacted {
                        return Err(
                            "waylode-ptyd sent unredacted output to redacted observer; refusing"
                                .into(),
                        );
                    }
                    self.pending.push_back(ObserverEvent::Output {
                        session: s,
                        data: payload,
                        redacted,
                    });
                }
                HostFrame::End { session: s } => {
                    self.pending.push_back(ObserverEvent::End { session: s });
                }
                HostFrame::Reply {
                    id,
                    ok: Some(_),
                    error: None,
                } if id == req_id => return Ok(()),
                HostFrame::Reply {
                    id,
                    error: Some(reason),
                    ..
                } if id == req_id => return Err(reason),
                HostFrame::Reply { .. }
                | HostFrame::Loss { .. }
                | HostFrame::Notice { .. }
                | HostFrame::ScanDrops { .. }
                | HostFrame::Exit { .. } => {}
            }
        }
    }

    /// Reads the next live observer event, waiting up to `timeout`.
    /// Returns `Ok(None)` on read timeout.
    pub fn next_event(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<ObserverEvent>, String> {
        if let Some(ev) = self.pending.pop_front() {
            return Ok(Some(ev));
        }
        let _ = self.reader.get_ref().set_read_timeout(timeout);
        loop {
            match proto::read_frame(&mut self.reader) {
                Ok(Some((header, payload))) => {
                    let frame: HostFrame = proto::decode(&header)
                        .map_err(|e| format!("decode observer frame: {e}"))?;
                    match frame {
                        HostFrame::Output { session, redacted } => {
                            if !redacted {
                                return Err(
                                    "waylode-ptyd sent unredacted output to redacted observer; refusing"
                                        .into(),
                                );
                            }
                            return Ok(Some(ObserverEvent::Output {
                                session,
                                data: payload,
                                redacted,
                            }));
                        }
                        HostFrame::End { session } => {
                            return Ok(Some(ObserverEvent::End { session }));
                        }
                        HostFrame::Reply { .. }
                        | HostFrame::Loss { .. }
                        | HostFrame::Notice { .. }
                        | HostFrame::ScanDrops { .. }
                        | HostFrame::Exit { .. } => continue,
                    }
                }
                Ok(None) => return Err("waylode-ptyd observer stream closed".into()),
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(err) => return Err(format!("read observer frame: {err}")),
            }
        }
    }

    pub fn close(self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_000_000;

    fn tail(bytes: &[u8]) -> PtyTail {
        PtyTail {
            bytes: bytes.to_vec(),
            truncated: false,
        }
    }

    fn live(streams: &mut PtyStreams, device: &str, session: &str, now: i64) -> WatchOutcome {
        streams.watch(device, session, true, true, now)
    }

    #[test]
    fn start_renew_and_stop() {
        let mut s = PtyStreams::default();
        assert_eq!(live(&mut s, "d1", "t1", T0), WatchOutcome::Started);
        assert_eq!(live(&mut s, "d1", "t1", T0 + 20_000), WatchOutcome::Renewed);
        assert_eq!(s.len(), 1);
        assert_eq!(s.watch("d1", "t1", false, true, T0), WatchOutcome::Stopped);
        assert!(s.is_empty());
        assert_eq!(
            s.watch("d1", "t1", false, true, T0),
            WatchOutcome::NotWatched
        );
    }

    #[test]
    fn lease_lapses_at_sixty_seconds_unless_renewed() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        live(&mut s, "d1", "t2", T0);
        live(&mut s, "d1", "t1", T0 + 30_000);
        assert!(s.expire(T0 + 59_999).is_empty());
        let gone = s.expire(T0 + 60_000);
        assert_eq!(gone, vec![event("d1", "t2", "expired")]);
        assert_eq!(s.len(), 1);
        assert!(s.expire(T0 + 89_999).is_empty());
        assert_eq!(s.expire(T0 + 90_000), vec![event("d1", "t1", "expired")]);
        assert!(s.is_empty());
    }

    #[test]
    fn a_device_holds_at_most_four_and_a_renewal_is_not_a_fifth() {
        let mut s = PtyStreams::default();
        for n in 0..4 {
            assert_eq!(
                live(&mut s, "d1", &format!("t{n}"), T0),
                WatchOutcome::Started
            );
        }
        assert_eq!(live(&mut s, "d1", "t4", T0), WatchOutcome::OverLimit);
        assert_eq!(live(&mut s, "d1", "t0", T0 + 1), WatchOutcome::Renewed);
        assert_eq!(live(&mut s, "d2", "t4", T0), WatchOutcome::Started);
        assert_eq!(s.len(), 5);
        s.watch("d1", "t1", false, true, T0);
        assert_eq!(live(&mut s, "d1", "t4", T0), WatchOutcome::Started);
    }

    #[test]
    fn an_unknown_terminal_is_refused_and_creates_nothing() {
        let mut s = PtyStreams::default();
        assert_eq!(
            s.watch("d1", "ghost", true, false, T0),
            WatchOutcome::UnknownSession
        );
        assert!(s.is_empty());
        live(&mut s, "d1", "t1", T0);
        assert_eq!(
            s.watch("d1", "t1", true, false, T0 + 50_000),
            WatchOutcome::UnknownSession
        );
        assert_eq!(s.expire(T0 + 60_000).len(), 1);
    }

    #[test]
    fn dropping_a_device_or_session_drops_only_matching_watches() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        live(&mut s, "d1", "t2", T0);
        live(&mut s, "d2", "t1", T0);
        let gone = s.retain_devices(&["d2".to_string()]);
        assert_eq!(gone.len(), 2);
        assert!(gone
            .iter()
            .all(|e| e.device == "d1" && e.what == "device_gone"));
        assert_eq!(s.len(), 1);

        let keep: BTreeSet<&str> = BTreeSet::new();
        assert_eq!(
            s.retain_sessions(&keep),
            vec![event("d2", "t1", "session_gone")]
        );
        assert!(s.is_empty());
    }

    #[test]
    fn seed_once_then_live_chunks_stream_without_resets_even_on_repetitive_redraws() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);

        let seed = s.seed_device("d1", "t1", &tail(b"$ ls\r\n"));
        assert_eq!(seed.len(), 1);
        assert_eq!(seed[0].chunk_seq, 1);
        assert_eq!(seed[0].data, [RESET, b"$ ls\r\n"].concat());

        // Second seed on an already-seeded watch is a no-op.
        assert!(s.seed_device("d1", "t1", &tail(b"ignored")).is_empty());

        // Repetitive spinner/TUI redraws emit raw live chunks with zero \x1bc resets.
        let frame = b"\x1b[2K\rspinner 1234567890\n".repeat(80);
        let mut seq = 2;
        for _ in 0..5 {
            let out = s
                .push_live_chunk("t1", &frame, true)
                .expect("redacted live chunk accepted");
            assert!(!out.is_empty());
            for em in &out {
                assert_eq!(em.chunk_seq, seq);
                assert!(em.data.len() <= CHUNK_RAW_BYTES);
                assert!(
                    !em.data.windows(RESET.len()).any(|w| w == RESET),
                    "live observer stream must never inject \\x1bc resets"
                );
                seq += 1;
            }
        }
    }

    #[test]
    fn unredacted_live_chunk_and_unredacted_transcript_fail_closed() {
        use crate::terminal::TranscriptTail;

        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        s.seed_device("d1", "t1", &tail(b"init"));

        assert!(
            s.push_live_chunk("t1", b"sk-ant-secret", false).is_err(),
            "unredacted live chunk must fail closed"
        );

        let found = |redacted: bool| {
            TranscriptRead::Found(TranscriptTail {
                data_b64: base64::engine::general_purpose::STANDARD.encode(b"out"),
                bytes: 3,
                retained: 3,
                total_bytes: 3,
                truncated: false,
                rotated: false,
                clipped: false,
                gap_markers: 0,
                unrecorded_bytes: 0,
                redacted,
                live: true,
                settled: true,
                recording_error: None,
                run_id: None,
            })
        };
        let ok = tail_from_read(found(true)).expect("redacted tail is accepted");
        assert_eq!(ok.bytes, b"out");
        assert_eq!(s.watched_sessions(), BTreeSet::from(["t1".to_string()]));
        live(&mut s, "d2", "t2", T0);
        let seeded = s
            .seed_from_read("d2", "t2", found(true))
            .expect("seed_from_read accepts redacted transcript");
        assert_eq!(seeded[0].data, [RESET, b"out"].concat());
        assert!(
            s.seed_from_read("d2", "t2", found(false)).is_err(),
            "seed_from_read must fail closed on unredacted transcript"
        );
        assert!(
            tail_from_read(found(false)).is_err(),
            "unredacted transcript tail must fail closed"
        );
        assert!(tail_from_read(TranscriptRead::Missing).is_err());
    }

    #[test]
    fn rehandshake_ends_watches_so_next_start_reseeds() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        live(&mut s, "d2", "t1", T0);
        s.seed_device("d1", "t1", &tail(b"one"));
        s.seed_device("d2", "t1", &tail(b"one"));
        assert_eq!(s.drop_device("d1"), vec![event("d1", "t1", "rehandshake")]);
        assert_eq!(s.len(), 1);

        assert_eq!(live(&mut s, "d1", "t1", T0 + 5_000), WatchOutcome::Started);
        let out = s.seed_device("d1", "t1", &tail(b"one two"));
        assert_eq!(out[0].data, [RESET, b"one two"].concat());
        assert_eq!(out[0].chunk_seq, 1);
    }

    #[test]
    fn clipped_seed_trims_to_line_start() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        let clipped = PtyTail {
            bytes: b"tial\x1b[3\nreal line\n".to_vec(),
            truncated: true,
        };
        let out = s.seed_device("d1", "t1", &clipped);
        assert_eq!(out[0].data, [RESET, b"real line\n"].concat());
    }

    #[test]
    fn a_full_chunk_seals_under_the_pty_frame_ceiling() {
        use waylode_protocol::wire::{ControlPlaneEvent, MAX_PTY_FRAME_BYTES};
        let evt = ControlPlaneEvent::PtyOutput {
            session_key: "k".repeat(200),
            chunk_seq: u64::MAX,
            data_b64: base64::engine::general_purpose::STANDARD
                .encode(vec![0xffu8; CHUNK_RAW_BYTES]),
        };
        let plaintext = serde_json::to_vec(&evt).unwrap();
        assert!(
            plaintext.len() + 8 + 16 <= MAX_PTY_FRAME_BYTES,
            "{} bytes",
            plaintext.len()
        );
    }
}
