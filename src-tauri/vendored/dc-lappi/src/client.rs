// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Single-deadline Unix-socket transport and fail-closed wire reply parser for
//! Lappi (`DevCouncil/protocols/lappi/wire.schema.json`).

#[cfg(unix)]
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::request::{SlotSpec, SlotType};

/// Cap on one request line and on one reply line, in bytes (newline excluded).
pub const MAX_PAYLOAD_BYTES: usize = 1_572_864;

/// The only wire `schema_version` this client speaks.
pub const SCHEMA_VERSION: u64 = 1;

/// Environment variable overriding the default Unix socket path.
pub const SOCKET_ENV: &str = "LAPPI_SOCKET";

/// Default Unix socket path relative to `$HOME`.
pub const SOCKET_RELATIVE_TO_HOME: &str = "Library/Caches/qd/qd.sock";

const MAX_KIND_CHARS: usize = 64;
const MAX_BACKEND_CHARS: usize = 256;

/// Closed reason vocabulary when an exchange ends as `unavailable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    SocketNotFound,
    ConnectRefused,
    Deadline,
    ClosedWithoutReply,
    ReplyOverCap,
    ReplyUnparseable,
}

impl UnavailableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SocketNotFound => "socket_not_found",
            Self::ConnectRefused => "connect_refused",
            Self::Deadline => "deadline",
            Self::ClosedWithoutReply => "closed_without_reply",
            Self::ReplyOverCap => "reply_over_cap",
            Self::ReplyUnparseable => "reply_unparseable",
        }
    }
}

/// Caller bookkeeping reason when an exchange was not sent (`not_asked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAskedReason {
    Disabled,
    ClassifierTyped,
    PatchTruncated,
    OverPayloadCap,
    NoRecordId,
    RequestNotBuilt,
    Unsupported,
}

impl NotAskedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ClassifierTyped => "classifier_typed",
            Self::PatchTruncated => "patch_truncated",
            Self::OverPayloadCap => "over_payload_cap",
            Self::NoRecordId => "no_record_id",
            Self::RequestNotBuilt => "request_not_built",
            Self::Unsupported => "unsupported_platform",
        }
    }
}

/// Closed six-way outcome vocabulary for one Lappi exchange.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    ModelAnswered {
        backend: String,
        slots: Map<String, Value>,
    },
    ModelAbstained {
        backend: String,
        slots: Map<String, Value>,
    },
    RequestRefused {
        kind: String,
    },
    BackendFailed {
        kind: String,
    },
    Unavailable {
        reason: UnavailableReason,
    },
    NotAsked {
        reason: NotAskedReason,
    },
}

impl Outcome {
    /// Wire spelling of this reading (`wire.schema.json` `outcomes`).
    pub fn reading(&self) -> &'static str {
        match self {
            Self::ModelAnswered { .. } => "model_answered",
            Self::ModelAbstained { .. } => "model_abstained",
            Self::RequestRefused { .. } => "request_refused",
            Self::BackendFailed { .. } => "backend_failed",
            Self::Unavailable { .. } => "unavailable",
            Self::NotAsked { .. } => "not_asked",
        }
    }

    pub fn asked(&self) -> bool {
        !matches!(self, Self::NotAsked { .. })
    }

    /// Refusal kind, backend error kind, or unavailable reason; `None` for
    /// answers and `not_asked`.
    pub fn kind(&self) -> Option<&str> {
        match self {
            Self::RequestRefused { kind } | Self::BackendFailed { kind } => Some(kind.as_str()),
            Self::Unavailable { reason } => Some(reason.as_str()),
            Self::ModelAnswered { .. } | Self::ModelAbstained { .. } | Self::NotAsked { .. } => {
                None
            }
        }
    }

    /// Answer backend and slots, for `model_answered` and `model_abstained`.
    pub fn answer(&self) -> Option<(&str, &Map<String, Value>)> {
        match self {
            Self::ModelAnswered { backend, slots } | Self::ModelAbstained { backend, slots } => {
                Some((backend.as_str(), slots))
            }
            _ => None,
        }
    }

    /// Chosen string value for a `choice` slot. Returns `None` for abstentions,
    /// degraded replies, and non-answers.
    pub fn chosen(&self, slot: &str) -> Option<&str> {
        let Self::ModelAnswered { slots, .. } = self else {
            return None;
        };
        let answer = slots.get(slot)?.as_object()?;
        if answer.get("noul").and_then(Value::as_bool) != Some(false) {
            return None;
        }
        if answer.get("degraded").and_then(Value::as_bool) != Some(false) {
            return None;
        }
        answer.get("value")?.as_str()
    }
}

/// Resolves `LAPPI_SOCKET`, else `$HOME/Library/Caches/qd/qd.sock`, else `None`.
pub fn socket_path() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(SOCKET_ENV) {
        if !explicit.is_empty() {
            return Some(PathBuf::from(explicit));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(SOCKET_RELATIVE_TO_HOME))
}

/// Sends one NDJSON request line over `socket` under a single wall-clock
/// deadline and parses the reply envelope strictly.
///
/// The deadline covers the write and the read. `std` has no timed connect for a
/// Unix socket, so on Linux a listener whose backlog is full can hold the connect
/// past it; macOS refuses such a connect at once.
pub fn ask(socket: &Path, line: &[u8], timeout: Duration) -> Outcome {
    ask_impl(socket, line, None, timeout)
}

/// Sends one NDJSON request line over `socket` under a single wall-clock
/// deadline and validates the reply strictly against `slots`.
pub fn ask_for_slots(socket: &Path, line: &[u8], slots: &[SlotSpec], timeout: Duration) -> Outcome {
    ask_impl(socket, line, Some(slots), timeout)
}

#[cfg(unix)]
fn ask_impl(
    socket: &Path,
    line: &[u8],
    expected_slots: Option<&[SlotSpec]>,
    timeout: Duration,
) -> Outcome {
    use crate::deadline::DeadlineStream;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    if line.len() > MAX_PAYLOAD_BYTES {
        return Outcome::NotAsked {
            reason: NotAskedReason::OverPayloadCap,
        };
    }
    if timeout.is_zero() {
        return Outcome::Unavailable {
            reason: UnavailableReason::Deadline,
        };
    }
    let deadline = Instant::now() + timeout;
    let path = socket.to_path_buf();
    let stream = match connect_within(deadline, move || UnixStream::connect(path)) {
        Ok(stream) => stream,
        Err(error) => {
            return Outcome::Unavailable {
                reason: connect_reason(&error),
            }
        }
    };
    let mut stream = DeadlineStream::new(stream, deadline);

    let mut framed = Vec::with_capacity(line.len() + 1);
    framed.extend_from_slice(line);
    framed.push(b'\n');
    // A failed write is not yet the outcome: an overloaded agent writes an
    // error envelope upon accept and closes immediately. Read first.
    let written = stream.write_all(&framed).and_then(|()| stream.flush());

    let mut reader = BufReader::new(stream);
    match (read_reply_line(&mut reader, MAX_PAYLOAD_BYTES), written) {
        (Ok(reply), _) => match expected_slots {
            Some(specs) => parse_reply_for_slots(&reply, specs),
            None => parse_reply(&reply),
        },
        (Err(_), Err(error)) => Outcome::Unavailable {
            reason: exchange_reason(&error),
        },
        (Err(reason), Ok(())) => Outcome::Unavailable { reason },
    }
}

#[cfg(not(unix))]
fn ask_impl(
    _socket: &Path,
    line: &[u8],
    _expected_slots: Option<&[SlotSpec]>,
    _timeout: Duration,
) -> Outcome {
    if line.len() > MAX_PAYLOAD_BYTES {
        return Outcome::NotAsked {
            reason: NotAskedReason::OverPayloadCap,
        };
    }
    Outcome::NotAsked {
        reason: NotAskedReason::Unsupported,
    }
}

/// Connects left waiting at once, per process, before further asks give up.
#[cfg(unix)]
const MAX_WAITING_CONNECTS: usize = 4;

/// Runs `connect` under `deadline`. A Unix connect to a socket whose backlog is
/// full blocks on Linux with no timeout of its own, so it waits on a thread
/// that is left behind if the deadline passes first.
#[cfg(unix)]
fn connect_within<T: Send + 'static>(
    deadline: std::time::Instant,
    connect: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    static WAITING: AtomicUsize = AtomicUsize::new(0);
    let expired = || io::Error::new(io::ErrorKind::TimedOut, "connect ran past its deadline");
    if WAITING.fetch_add(1, Ordering::AcqRel) >= MAX_WAITING_CONNECTS {
        WAITING.fetch_sub(1, Ordering::AcqRel);
        return Err(expired());
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("lappi-connect".into())
        .spawn(move || {
            let connected = connect();
            WAITING.fetch_sub(1, Ordering::AcqRel);
            // Nobody listens once the deadline has passed; the stream closes.
            let _ = sender.send(connected);
        });
    if let Err(error) = spawned {
        WAITING.fetch_sub(1, Ordering::AcqRel);
        return Err(error);
    }
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    receiver
        .recv_timeout(left)
        .unwrap_or_else(|_| Err(expired()))
}

#[cfg(unix)]
fn connect_reason(error: &io::Error) -> UnavailableReason {
    match error.kind() {
        io::ErrorKind::NotFound => UnavailableReason::SocketNotFound,
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => UnavailableReason::Deadline,
        _ => UnavailableReason::ConnectRefused,
    }
}

#[cfg(unix)]
fn exchange_reason(error: &io::Error) -> UnavailableReason {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => UnavailableReason::Deadline,
        _ => UnavailableReason::ClosedWithoutReply,
    }
}

#[cfg(unix)]
fn read_reply_line<R: BufRead>(reader: R, cap: usize) -> Result<Vec<u8>, UnavailableReason> {
    let mut buf = Vec::new();
    let mut limited = reader.take(cap as u64 + 1);
    limited
        .read_until(b'\n', &mut buf)
        .map_err(|error| exchange_reason(&error))?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.len() > cap {
            return Err(UnavailableReason::ReplyOverCap);
        }
        return Ok(buf);
    }
    if buf.len() > cap {
        Err(UnavailableReason::ReplyOverCap)
    } else {
        Err(UnavailableReason::ClosedWithoutReply)
    }
}

/// Strictly parses one wire reply line. Any deviation from the three documented
/// envelopes yields `Outcome::Unavailable { reason: ReplyUnparseable }`.
pub fn parse_reply(line: &[u8]) -> Outcome {
    parse_envelope(line, None).unwrap_or(Outcome::Unavailable {
        reason: UnavailableReason::ReplyUnparseable,
    })
}

/// Strictly parses one wire reply line and validates every slot against
/// `expected_slots` (names, types, choice option membership, and span bounds).
pub fn parse_reply_for_slots(line: &[u8], expected_slots: &[SlotSpec]) -> Outcome {
    parse_envelope(line, Some(expected_slots)).unwrap_or(Outcome::Unavailable {
        reason: UnavailableReason::ReplyUnparseable,
    })
}

/// Accepts any JSON in which no object names a key twice. `serde_json::Value`
/// keeps the last of two, so a reply could say two things and be read as one.
struct NoRepeatedKeys;

impl<'de> serde::Deserialize<'de> for NoRepeatedKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NoRepeatedKeys)
    }
}

impl<'de> serde::de::Visitor<'de> for NoRepeatedKeys {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON with no repeated keys")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut items: A) -> Result<Self, A::Error> {
        while items.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut entries: A) -> Result<Self, A::Error> {
        let mut seen = std::collections::HashSet::new();
        while let Some(key) = entries.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(serde::de::Error::custom("a key is repeated"));
            }
            entries.next_value::<Self>()?;
        }
        Ok(self)
    }
}

fn parse_envelope(line: &[u8], expected_slots: Option<&[SlotSpec]>) -> Option<Outcome> {
    serde_json::from_slice::<NoRepeatedKeys>(line).ok()?;
    let value: Value = serde_json::from_slice(line).ok()?;
    let envelope = value.as_object()?;
    if envelope.get("schema_version")?.as_u64()? != SCHEMA_VERSION {
        return None;
    }
    match envelope.get("status")?.as_str()? {
        "ok" => parse_answer(envelope, expected_slots),
        "refused" => {
            exact_keys(
                envelope,
                &["status", "schema_version", "refusal", "message"],
            )?;
            envelope.get("message")?.as_str()?;
            let kind = typed_kind(envelope.get("refusal")?)?;
            Some(Outcome::RequestRefused { kind })
        }
        "error" => {
            exact_keys(envelope, &["status", "schema_version", "error", "message"])?;
            envelope.get("message")?.as_str()?;
            let kind = typed_kind(envelope.get("error")?)?;
            Some(Outcome::BackendFailed { kind })
        }
        _ => None,
    }
}

fn parse_answer(
    envelope: &Map<String, Value>,
    expected_slots: Option<&[SlotSpec]>,
) -> Option<Outcome> {
    exact_keys(
        envelope,
        &["status", "schema_version", "backend", "degraded", "slots"],
    )?;
    let backend = envelope.get("backend")?.as_str()?;
    if !is_valid_backend(backend) {
        return None;
    }
    let degraded = envelope.get("degraded")?.as_bool()?;
    let slots = envelope.get("slots")?.as_object()?;
    if slots.is_empty() {
        return None;
    }
    if let Some(specs) = expected_slots {
        if slots.len() != specs.len() {
            return None;
        }
        for spec in specs {
            let slot = slots.get(spec.name)?;
            validate_slot_against_spec(slot, spec, degraded)?;
        }
    }
    let mut every_noul = true;
    for slot in slots.values() {
        let noul = validate_slot_envelope(slot, degraded)?;
        every_noul &= noul;
    }
    let backend = backend.to_string();
    let slots = slots.clone();
    if degraded || every_noul {
        Some(Outcome::ModelAbstained { backend, slots })
    } else {
        Some(Outcome::ModelAnswered { backend, slots })
    }
}

fn validate_slot_envelope(slot: &Value, envelope_degraded: bool) -> Option<bool> {
    let slot = slot.as_object()?;
    exact_keys(
        slot,
        &["value", "conformal_set", "score", "noul", "degraded"],
    )?;
    let noul = slot.get("noul")?.as_bool()?;
    if slot.get("value")?.is_null() != noul {
        return None;
    }
    if slot.get("degraded")?.as_bool()? != envelope_degraded {
        return None;
    }
    let score = slot.get("score")?.as_f64()?;
    if !score.is_finite() || !(0.0..=1.0).contains(&score) {
        return None;
    }
    match slot.get("conformal_set")? {
        Value::Null => {}
        Value::Array(items) => {
            if !items.iter().all(Value::is_string) {
                return None;
            }
        }
        _ => return None,
    }
    Some(noul)
}

fn validate_slot_against_spec(
    slot: &Value,
    spec: &SlotSpec,
    envelope_degraded: bool,
) -> Option<()> {
    let noul = validate_slot_envelope(slot, envelope_degraded)?;
    let slot = slot.as_object()?;
    let value = slot.get("value")?;
    let conformal = slot.get("conformal_set")?;
    match spec.slot_type {
        SlotType::Choice => {
            if !noul {
                let chosen = value.as_str()?;
                if !spec.options.contains(&chosen) {
                    return None;
                }
            }
            if let Value::Array(items) = conformal {
                for item in items {
                    let s = item.as_str()?;
                    if !spec.options.contains(&s) {
                        return None;
                    }
                }
            }
        }
        SlotType::Span => {
            if !noul {
                let span = value.as_object()?;
                exact_keys(span, &["start_line", "end_line"])?;
                let start = span.get("start_line")?.as_u64()?;
                let end = span.get("end_line")?.as_u64()?;
                if end < start {
                    return None;
                }
            }
            if !conformal.is_null() {
                return None;
            }
        }
    }
    Some(())
}

/// `^[!-~]{1,256}$` per `wire.schema.json`.
fn is_valid_backend(s: &str) -> bool {
    let len = s.len();
    (1..=MAX_BACKEND_CHARS).contains(&len) && s.bytes().all(|b| (b'!'..=b'~').contains(&b))
}

/// `^[a-z][a-z0-9_]{0,63}$` per `wire.schema.json`.
fn typed_kind(value: &Value) -> Option<String> {
    let kind = value.as_object()?.get("kind")?.as_str()?;
    let bytes = kind.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_KIND_CHARS {
        return None;
    }
    if !bytes[0].is_ascii_lowercase() {
        return None;
    }
    let valid = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_');
    valid.then(|| kind.to_string())
}

fn exact_keys(object: &Map<String, Value>, expected: &[&str]) -> Option<()> {
    let known = object.keys().all(|key| expected.contains(&key.as_str()));
    let complete = expected.iter().all(|key| object.contains_key(*key));
    (known && complete).then_some(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn close_before_newline_is_closed_without_reply() {
        let partial: &[u8] = br#"{"status":"ok""#;
        assert_eq!(
            read_reply_line(partial, 64),
            Err(UnavailableReason::ClosedWithoutReply)
        );
        let nothing: &[u8] = b"";
        assert_eq!(
            read_reply_line(nothing, 64),
            Err(UnavailableReason::ClosedWithoutReply)
        );
        let over: &[u8] = &[b'x'; 65];
        assert_eq!(
            read_reply_line(over, 64),
            Err(UnavailableReason::ReplyOverCap)
        );
        let exact: Vec<u8> = [vec![b'y'; 64], vec![b'\n']].concat();
        assert_eq!(read_reply_line(exact.as_slice(), 64), Ok(vec![b'y'; 64]));
    }

    #[test]
    fn a_connect_that_never_returns_ends_at_the_deadline() {
        let started = std::time::Instant::now();
        let outcome = connect_within(started + Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert_eq!(
            outcome.map_err(|error| error.kind()),
            Err(io::ErrorKind::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
