//! Read-only terminal output streaming driven by offset-indexed transcript push
//! notifications from `waylode-ptyd`.
//!
//! Everything here is pure state and cursor arithmetic; the caller owns the
//! clock, the `waylode-ptyd` observer socket, and the `TranscriptRange` RPC,
//! handing them in. That keeps lease tracking, seeding, incremental range
//! advancement, and fail-closed redaction checks testable without a relay.
//!
//! # Rules
//!
//! * A watch is a lease of [`LEASE_MS`] the phone renews by sending the watch
//!   again. At most [`MAX_WATCHES_PER_DEVICE`] per device. Unknown terminals
//!   are refused. A device's watches end with its Noise session.
//! * Each `(device, session)` watch tracks its monotonic byte offset cursor
//!   (`Option<u64>`). When `waylode-ptyd` emits `HostFrame::TranscriptAdvanced`,
//!   the host fetches strictly the redacted bytes after that cursor via
//!   `Request::TranscriptRange` — no 2-second poll timer and no anchor matching.
//! * Output is always host-redacted; a range chunk not marked `redacted: true`
//!   fails closed and is never sent ([`range_from_read`]).
//! * Audit events name device and terminal only, never bytes.

#[cfg(unix)]
use crate::terminal::host::proto::TranscriptRangeRead;
// Only the Unix-gated range reader and the tests encode or decode.
#[cfg_attr(not(unix), allow(unused_imports))]
use base64::Engine as _;
use std::collections::{BTreeMap, BTreeSet};

/// A watch ends this long after its last start/renew.
#[allow(dead_code)]
pub(crate) const LEASE_MS: i64 = 60_000;
/// Most terminals one device may watch at once.
#[allow(dead_code)]
pub(crate) const MAX_WATCHES_PER_DEVICE: usize = 4;
/// Maximum redacted bytes fetched per `TranscriptRange` request (and initial
/// seed window).
#[allow(dead_code)]
pub(crate) const RANGE_MAX_BYTES: usize = 64 * 1024;
/// Raw bytes per `PtyOutput`. The 16 KiB `FrameClass::Pty` ceiling applies to
/// the encrypted JSON event, in which the bytes are base64 (4/3 larger), so a
/// raw chunk must stay well under 12 KiB.
pub(crate) const CHUNK_RAW_BYTES: usize = 8 * 1024;
/// `ESC c` (RIS): a full terminal reset, scrollback included. Opens every
/// seed or reset replacement so the phone's screen starts clean.
pub(crate) const RESET: &[u8] = b"\x1bc";
/// How far into a clipped replacement to look for the first line break.
const HEAD_TRIM_WINDOW: usize = 4 * 1024;

/// One offset-indexed read of a terminal's redacted transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyRangeChunk {
    /// Host-redacted output bytes strictly after the requested offset (or the
    /// seed/replacement window when `reset == true`).
    pub bytes: Vec<u8>,
    /// Monotonic byte offset cursor to pass on the next incremental fetch.
    pub next_offset: u64,
    /// True when the requested offset fell behind retained history or this was
    /// an initial seed (`after_offset == None`), so the receiver must reset
    /// before displaying `bytes`.
    pub reset: bool,
    /// True when older output was clipped from the front of a reset window.
    pub truncated: bool,
}

/// Decodes a `TranscriptRangeRead` reply, failing closed if the host did not
/// mark the chunk as redacted or reported an unreadable/unavailable store.
#[cfg(unix)]
pub(crate) fn range_from_read(read: TranscriptRangeRead) -> Result<PtyRangeChunk, String> {
    match read {
        TranscriptRangeRead::Found(chunk) => {
            if !chunk.redacted {
                return Err("transcript range was not redacted; not sent".into());
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(chunk.data_b64.as_bytes())
                .map_err(|e| format!("transcript range is not base64: {e}"))?;
            Ok(PtyRangeChunk {
                bytes,
                next_offset: chunk.next_offset,
                reset: chunk.reset,
                truncated: chunk.truncated,
            })
        }
        TranscriptRangeRead::Missing => Err("no transcript recorded for this terminal".into()),
        TranscriptRangeRead::Unreadable { reason }
        | TranscriptRangeRead::Reused { reason }
        | TranscriptRangeRead::Unavailable { reason } => Err(reason),
    }
}

/// Callback fetching one offset-indexed redacted transcript chunk for a session.
pub(crate) type RangeFetch<'a> =
    &'a mut dyn FnMut(&str, Option<u64>) -> Result<PtyRangeChunk, String>;

/// What a start/stop request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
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

/// One `PtyOutput` chunk to seal and send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Emission {
    pub device: String,
    pub session_key: String,
    pub chunk_seq: u64,
    pub data: Vec<u8>,
}

/// How a device's screen transitions on an offset-indexed transcript range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RangeUpdate {
    Unchanged,
    /// Redacted bytes that strictly continue from the device's cursor offset.
    Append(Vec<u8>),
    /// A full replacement (initial seed or rotation fallback), starting with [`RESET`].
    Replace(Vec<u8>),
}

fn replacement(bytes: &[u8], truncated: bool) -> Vec<u8> {
    let mut start = 0;
    if truncated {
        // A clipped window may start mid-escape-sequence or mid-UTF-8 char.
        // Begin at the next line break when one is close.
        let window = &bytes[..bytes.len().min(HEAD_TRIM_WINDOW)];
        if let Some(nl) = window.iter().position(|b| *b == b'\n') {
            start = nl + 1;
        }
    }
    let mut out = Vec::with_capacity(RESET.len() + bytes.len() - start);
    out.extend_from_slice(RESET);
    out.extend_from_slice(&bytes[start..]);
    out
}

/// Decides what to emit for a watch given whether it has already been seeded
/// and the offset-indexed [`PtyRangeChunk`] returned by `waylode-ptyd`.
///
/// Because the host tracks exact monotonic byte offsets and returns strictly
/// the redacted bytes after the device's cursor, repeated redraw frames always
/// produce [`RangeUpdate::Append`] with zero `\x1bc` resets.
pub(crate) fn plan_range_update(seeded: bool, chunk: &PtyRangeChunk) -> RangeUpdate {
    if !seeded || chunk.reset {
        return RangeUpdate::Replace(replacement(&chunk.bytes, chunk.truncated));
    }
    if chunk.bytes.is_empty() {
        return RangeUpdate::Unchanged;
    }
    RangeUpdate::Append(chunk.bytes.clone())
}

#[derive(Debug)]
struct Watch {
    #[allow(dead_code)]
    expires_ms: i64,
    /// Monotonic transcript byte offset last sent to this device; `None` until
    /// the initial seed goes out.
    cursor_offset: Option<u64>,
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
    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.watches.len()
    }

    /// Distinct session keys currently watched by at least one device.
    #[allow(dead_code)]
    pub(crate) fn watched_sessions(&self) -> BTreeSet<String> {
        self.watches.keys().map(|(_, s)| s.clone()).collect()
    }

    /// Starts, renews or ends one watch. `known` is whether `session` is in
    /// the terminal list this device was sent.
    #[allow(dead_code)]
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
                cursor_offset: None,
                next_seq: 1,
            },
        );
        WatchOutcome::Started
    }

    /// Ends watches whose lease has run out.
    #[allow(dead_code)]
    pub(crate) fn expire(&mut self, now_ms: i64) -> Vec<AuditEvent> {
        self.remove_where("expired", |_, w| w.expires_ms <= now_ms)
    }

    /// Ends every watch of a device whose Noise session is gone.
    #[allow(dead_code)]
    pub(crate) fn retain_devices(&mut self, live: &[String]) -> Vec<AuditEvent> {
        self.remove_where("device_gone", |(device, _), _| !live.contains(device))
    }

    /// Ends every watch of one device after a Noise rehandshake so the next
    /// watch starts with a fresh seed.
    #[allow(dead_code)]
    pub(crate) fn drop_device(&mut self, device: &str) -> Vec<AuditEvent> {
        self.remove_where("rehandshake", |(d, _), _| d == device)
    }

    /// Ends watches on terminals that are no longer in the terminal list.
    #[allow(dead_code)]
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

    /// Advances all watches on `session` (optionally limited to `only_device`)
    /// by fetching each distinct cursor offset once via `fetch`.
    ///
    /// A failed read sends nothing and leaves the watch's cursor untouched so
    /// the next push notification retries cleanly.
    pub(crate) fn advance_session(
        &mut self,
        session: &str,
        only_device: Option<&str>,
        fetch: RangeFetch<'_>,
    ) -> Vec<Emission> {
        // Deduplicate fetches across devices that share the same cursor offset.
        let mut fetched: BTreeMap<Option<u64>, Option<PtyRangeChunk>> = BTreeMap::new();
        for ((device, s), watch) in self.watches.iter() {
            if s != session || only_device.is_some_and(|only| only != device) {
                continue;
            }
            fetched
                .entry(watch.cursor_offset)
                .or_insert_with(|| fetch(session, watch.cursor_offset).ok());
        }

        let mut out = Vec::new();
        for ((device, s), watch) in self.watches.iter_mut() {
            if s != session || only_device.is_some_and(|only| only != device) {
                continue;
            }
            let Some(Some(chunk)) = fetched.get(&watch.cursor_offset) else {
                continue;
            };
            let seeded = watch.cursor_offset.is_some();
            let update = plan_range_update(seeded, chunk);
            watch.cursor_offset = Some(chunk.next_offset);
            let payload = match update {
                RangeUpdate::Unchanged => continue,
                RangeUpdate::Append(bytes) | RangeUpdate::Replace(bytes) => bytes,
            };
            for part in payload.chunks(CHUNK_RAW_BYTES) {
                out.push(Emission {
                    device: device.clone(),
                    session_key: session.to_owned(),
                    chunk_seq: watch.next_seq,
                    data: part.to_vec(),
                });
                watch.next_seq += 1;
            }
        }
        out
    }

    /// Advances every watched session (optionally limited to `only_device`).
    #[allow(dead_code)]
    pub(crate) fn advance_all(
        &mut self,
        only_device: Option<&str>,
        fetch: RangeFetch<'_>,
    ) -> Vec<Emission> {
        let sessions: BTreeSet<String> = self
            .watches
            .keys()
            .filter(|(d, _)| only_device.is_none_or(|only| only == d))
            .map(|(_, s)| s.clone())
            .collect();
        let mut out = Vec::new();
        for session in sessions {
            out.extend(self.advance_session(&session, only_device, fetch));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::terminal::host::proto::TranscriptRangeChunk;

    const T0: i64 = 1_000_000;

    fn live(streams: &mut PtyStreams, device: &str, session: &str, now: i64) -> WatchOutcome {
        streams.watch(device, session, true, true, now)
    }

    #[test]
    fn repeated_redraw_frames_append_incrementally_with_zero_resets() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);

        let frame: Vec<u8> = (0..128u32)
            .flat_map(|n| format!("spin {n:04}    \n").into_bytes())
            .collect();
        let mut log = b"header\n".to_vec();
        log.extend_from_slice(&frame);

        let fetch_from_log = |log: &[u8], after: Option<u64>| -> Result<PtyRangeChunk, String> {
            let total = log.len() as u64;
            match after {
                None => Ok(PtyRangeChunk {
                    bytes: log.to_vec(),
                    next_offset: total,
                    reset: true,
                    truncated: false,
                }),
                Some(off) => {
                    let start = (off as usize).min(log.len());
                    Ok(PtyRangeChunk {
                        bytes: log[start..].to_vec(),
                        next_offset: total,
                        reset: false,
                        truncated: false,
                    })
                }
            }
        };

        // Initial seed sends RESET + initial content.
        let seed = s.advance_session("t1", None, &mut |_, after| fetch_from_log(&log, after));
        assert_eq!(seed.len(), 1);
        assert!(seed[0].data.starts_with(RESET));
        assert_eq!(seed[0].chunk_seq, 1);

        // Append real output + identical redraw frame twice: neither incremental
        // update emits a RESET (`\x1bc`).
        let mut delta = b"real change between redraws\n".to_vec();
        delta.extend_from_slice(&frame);
        log.extend_from_slice(&delta);

        let inc1 = s.advance_session("t1", None, &mut |_, after| fetch_from_log(&log, after));
        assert!(!inc1.is_empty());
        assert!(!inc1[0].data.starts_with(RESET));
        let rebuilt1: Vec<u8> = inc1.into_iter().flat_map(|e| e.data).collect();
        assert_eq!(rebuilt1, delta);

        // Identical frame redrawn again: still pure append, zero resets.
        log.extend_from_slice(&frame);
        let inc2 = s.advance_session("t1", None, &mut |_, after| fetch_from_log(&log, after));
        assert!(!inc2.is_empty());
        assert!(!inc2[0].data.starts_with(RESET));
        let rebuilt2: Vec<u8> = inc2.into_iter().flat_map(|e| e.data).collect();
        assert_eq!(rebuilt2, frame);
    }

    #[test]
    fn start_renew_stop_and_lease_expiry() {
        let mut s = PtyStreams::default();
        assert_eq!(live(&mut s, "d1", "t1", T0), WatchOutcome::Started);
        assert_eq!(live(&mut s, "d1", "t1", T0 + 20_000), WatchOutcome::Renewed);
        assert_eq!(s.len(), 1);
        assert!(s.expire(T0 + 79_999).is_empty());
        assert_eq!(s.expire(T0 + 80_000), vec![event("d1", "t1", "expired")]);
        assert!(s.is_empty());
    }

    #[test]
    fn two_devices_at_same_cursor_share_one_range_fetch() {
        let mut s = PtyStreams::default();
        live(&mut s, "d1", "t1", T0);
        live(&mut s, "d2", "t1", T0);

        let mut calls = 0usize;
        let out = s.advance_session("t1", None, &mut |_, after| {
            calls += 1;
            assert_eq!(after, None);
            Ok(PtyRangeChunk {
                bytes: b"hello".to_vec(),
                next_offset: 5,
                reset: true,
                truncated: false,
            })
        });
        assert_eq!(calls, 1);
        assert_eq!(out.len(), 2);

        let mut inc_calls = 0usize;
        let inc = s.advance_session("t1", None, &mut |_, after| {
            inc_calls += 1;
            assert_eq!(after, Some(5));
            Ok(PtyRangeChunk {
                bytes: b" world".to_vec(),
                next_offset: 11,
                reset: false,
                truncated: false,
            })
        });
        assert_eq!(inc_calls, 1);
        assert_eq!(inc.len(), 2);
        assert!(inc.iter().all(|e| e.data == b" world"));
    }

    // The range reply types live in the host protocol, which only Unix builds.
    #[cfg(unix)]
    #[test]
    fn range_from_read_fails_closed_when_not_redacted_or_unreadable() {
        let mk = |redacted: bool| {
            TranscriptRangeRead::Found(TranscriptRangeChunk {
                data_b64: base64::engine::general_purpose::STANDARD.encode(b"out"),
                from_offset: 0,
                next_offset: 3,
                total_bytes: 3,
                reset: false,
                truncated: false,
                redacted,
                live: true,
                settled: true,
                recording_error: None,
                run_id: None,
            })
        };
        let ok = range_from_read(mk(true)).expect("redacted chunk accepted");
        assert_eq!(ok.bytes, b"out");
        assert_eq!(ok.next_offset, 3);
        assert!(
            range_from_read(mk(false)).is_err(),
            "unredacted must fail closed"
        );
        assert!(range_from_read(TranscriptRangeRead::Missing).is_err());
        assert!(range_from_read(TranscriptRangeRead::Unreadable {
            reason: "store failed to open".into(),
        })
        .is_err());
        assert!(range_from_read(TranscriptRangeRead::Unavailable {
            reason: "redaction unavailable".into(),
        })
        .is_err());
    }

    #[test]
    fn clipped_reset_window_trims_to_line_start() {
        let chunk = PtyRangeChunk {
            bytes: b"tial\x1b[3\nreal line\n".to_vec(),
            next_offset: 100,
            reset: true,
            truncated: true,
        };
        assert_eq!(
            plan_range_update(true, &chunk),
            RangeUpdate::Replace([RESET, b"real line\n"].concat())
        );
    }
}
