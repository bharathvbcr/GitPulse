// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Codex rollouts, read as a transcript source.
//!
//! Codex writes one JSONL file per thread under
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl` (`CODEX_HOME`
//! defaults to `~/.codex`). Every line is an envelope `{"timestamp", "ordinal",
//! "type", "payload"}`, as the Codex CLI `0.149.1` writes it (the rollouts on the
//! build machine); the tool-call payloads are Codex's protocol types. Read:
//!
//! * `session_meta` is the first line. Its payload carries the thread `id`, the
//!   `cwd` and the `cli_version`. Nothing else on a line says which thread or
//!   directory it belongs to, so the reader keeps them, and a read that starts
//!   mid-file (the cursor resumed) takes them from what was saved with the
//!   cursor (`SavedContext`), or, when nothing usable was, by replaying the file's
//!   context lines from its start, under a byte budget (`CodexParser::recover`).
//! * `turn_context` carries the `cwd` of the turn that follows.
//! * A command or a file edit is a `response_item` tool call, in one of the
//!   structured shapes `scan_payload` lists, read from Codex's own protocol types
//!   (`function_call` `exec_command` / `shell`, `local_shell_call`,
//!   `custom_tool_call` `apply_patch`). A patch's edits are its `*** Add File:` /
//!   `*** Update File:` / `*** Delete File:` / `*** Move to:` header lines.
//! * `event_msg`, `compacted`, `world_state`, `inter_agent_communication_metadata`
//!   and every other `response_item` (messages, reasoning, tool outputs, calls to
//!   tools that change nothing) cannot hold a call.
//!
//! # Code mode is parsed, within bounds
//!
//! The Codex SDK's code mode writes a `custom_tool_call` named `exec` whose
//! `input` is a JavaScript program that calls `tools.exec_command(...)` and
//! `tools.apply_patch(...)`. An earlier hand-written reader of that text was wrong
//! both ways (real calls lost to a division it took for a regex, fake ones made of
//! a regex literal), so [`js`] reads the program with a real grammar instead.
//! Straight-line calls with literal arguments become rows exactly as the
//! structured shapes do; every other call, and every program too large, too slow
//! or too deep to read, is counted with a reason and never a row. `js` states the
//! whole contract.
//!
//! Anything else is counted too, never guessed at: a line that is not an envelope
//! of a known `type`, a call to a shell or patch tool in a shape this reader does
//! not know (a `shell_command`, an `exec_command` whose arguments do not parse, a
//! `local_shell_call` of another action). The format moves, and a count of what
//! was not read is what keeps a partial history from reading as a whole one.
//!
//! Like Claude's reader, only the commands and paths an agent executed are
//! extracted; prompts, reasoning and prose are never kept. A `turn_context` also
//! gives a row that names the turn's model. Nothing else it holds is recorded as
//! an input: the names Codex gives those fields have not been confirmed, so they
//! read as missing.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::context;
use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{CallResult, LineOrigin, ToolCall, PENDING_MAX_AGE_MS};
use crate::trace::inputs::InputKind;

mod js;

/// The variable that moves the Codex rollout directory, as
/// `GITPULSE_TRANSCRIPT_ROOT` moves Claude's. It wins over `CODEX_HOME`.
pub(crate) const ROOT_ENV: &str = "GITPULSE_CODEX_TRANSCRIPT_ROOT";

/// The most of one rollout replayed from its start, on a resume, to recover what
/// its `session_meta` and `turn_context` lines said. A rollout resumed past it
/// with no usable [`SavedContext`] has its calls counted unread rather than placed
/// by a directory that may be stale; below it, the replay is paid for from the pass's budget
/// ([`super::source::RESUME_PASS_BYTES`]) and deferred, never dropped, when that runs out.
const RESUME_FILE_BYTES: u64 = 128 << 20;

/// The longest single line read on a resume (the `session_meta` line carries the
/// whole system prompt).
const RESUME_LINE_BYTES: u64 = 8 << 20;

/// The most a cursor's saved context may take in the ledger. It holds a thread
/// id, a directory, a version and a model; text longer than this is not those,
/// and is recovered from the file instead.
const SAVED_CONTEXT_BYTES: usize = 16 << 10;

// Replays of a rollout's start on this thread: what the "a resume reads only
// what was appended" tests count.
#[cfg(test)]
thread_local! {
    pub(super) static RECOVERIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The directory Codex keeps its rollouts in.
pub(super) fn sessions_root() -> Option<SourceRoot> {
    // A test that gave its thread a transcript root reads that one only: the
    // variables below may be another test's.
    #[cfg(test)]
    if super::test_transcript_root::get().is_some() {
        return None;
    }
    if let Some(path) = std::env::var_os(ROOT_ENV).filter(|p| !p.is_empty()) {
        return Some(SourceRoot {
            path: PathBuf::from(path),
            explicit: true,
        });
    }
    // Codex's own home: `CODEX_HOME`, else `~/.codex`; an empty value is
    // unset (`codex-rs/utils/home-dir/src/lib.rs`). Its sessions are below it.
    let home = std::env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| super::dirs_home().map(|home| home.join(".codex")));
    home.map(|home| SourceRoot {
        path: home.join("sessions"),
        explicit: false,
    })
}

pub(super) struct CodexSource;

impl TranscriptSource for CodexSource {
    fn name(&self) -> &'static str {
        "Codex"
    }

    fn actor_id(&self) -> &'static str {
        "codex"
    }

    fn roots(&self) -> SourceRoots {
        SourceRoots::one(sessions_root())
    }

    fn legacy_floor(&self) -> bool {
        false
    }

    fn reports_unwalkable_root(&self) -> bool {
        true
    }

    fn optional(&self) -> bool {
        true
    }

    fn open(
        &self,
        path: &Path,
        start: u64,
        saved: Option<&str>,
        budget: &mut u64,
    ) -> Option<Box<dyn RecordParser>> {
        if let Some(parser) = saved.and_then(|raw| CodexParser::restore(raw, start)) {
            return Some(Box::new(parser));
        }
        let mut parser = CodexParser::default();
        if start > RESUME_FILE_BYTES {
            // Never replayable: what follows is counted, not placed.
            parser.lost = true;
        } else if start > 0 {
            if start > *budget {
                return None;
            }
            *budget -= start;
            parser.recover(path, start);
        }
        Some(Box::new(parser))
    }

    fn recognises(&self, path: &Path) -> bool {
        first_line_is_session_meta(path)
    }
}

/// Whether the file's first line is a Codex `session_meta` envelope: the one
/// thing no Claude transcript starts with.
fn first_line_is_session_meta(path: &Path) -> bool {
    use std::io::{BufRead, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(file.take(RESUME_LINE_BYTES));
    let mut line = Vec::new();
    // Blank lines first, as the main reader skips them.
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return false,
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(_) => break,
        }
    }
    let Ok(text) = std::str::from_utf8(&line) else {
        return false;
    };
    serde_json::from_str::<Head<'_>>(text)
        .is_ok_and(|head| head.kind.as_deref() == Some("session_meta") && head.payload.is_some())
}

/// The most calls waiting for their output at once. A call pushed out by a
/// newer one is written unpaired, leaving its result unobserved.
const MAX_PENDING: usize = 256;

/// A call waiting for its `function_call_output` or `custom_tool_call_output`.
struct Held {
    call: ToolCall,
    /// True when this call came from a multi-call or partially-unread code-mode
    /// `exec` script sharing one `call_id`: one outer output cannot prove each
    /// individual inner command succeeded, so the outcome fails closed.
    shared_output: bool,
    /// The turn's directory and model where the call was read: what a cursor
    /// left at its line resumes with.
    cwd: String,
    model: Option<String>,
}

/// What the lines before a cursor said about the ones after it, saved with the
/// cursor so a resume does not replay them. Only what every row already carries:
/// no command, path of an edit or text of a session.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedContext {
    /// The offset this was taken at. A build that does not know this column
    /// moves the cursor and leaves the text behind, so a text for another
    /// offset is stale and is not used.
    at: u64,
    thread: String,
    cwd: String,
    version: String,
    model: Option<String>,
}

/// What a rollout's earlier lines said about the ones after them.
#[derive(Default)]
struct CodexParser {
    thread: String,
    cwd: String,
    version: String,
    /// The model of the turn being read, as the last context line named it.
    model: Option<String>,
    /// A resume could not recover the context it needs (the rollout's start was
    /// not read in full), so no call after it can be placed.
    lost: bool,
    /// A line was skipped unseen, and it may have been a context line. Only a
    /// replay, which looks at the head of such a line, can say.
    unsure: bool,
    /// Byte offset and content digest of the line currently being parsed.
    line: Option<(u64, u64)>,
    /// Calls with a `call_id` waiting for their output record, in arrival order.
    pending: VecDeque<Held>,
    /// Newest parsed event timestamp seen in this rollout (epoch ms), used to
    /// expire pending calls past [`PENDING_MAX_AGE_MS`].
    newest_ms: Option<u64>,
}

/// The envelope, read without building the payload.
#[derive(Deserialize)]
struct Head<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    payload: Option<serde::de::IgnoredAny>,
}

/// Envelope `type`s that cannot hold a tool call.
const INERT: [&str; 4] = [
    "event_msg",
    "compacted",
    "world_state",
    "inter_agent_communication_metadata",
];

/// Payload `type`s of a `response_item` that can be a tool call, matched as the
/// quoted JSON string so the common line is not parsed at all.
const CALL_NEEDLES: [&str; 3] = [
    "\"custom_tool_call\"",
    "\"function_call\"",
    "\"local_shell_call\"",
];

/// Payload `type`s of a `response_item` that carry a tool call's output.
const OUTPUT_NEEDLES: [&str; 2] = ["\"function_call_output\"", "\"custom_tool_call_output\""];

impl RecordParser for CodexParser {
    fn locate(&mut self, offset: u64, digest: u64) {
        self.line = Some((offset, digest));
    }

    fn held_from(&self) -> Option<u64> {
        self.pending
            .iter()
            .filter_map(|held| held.call.origin.map(|o| o.offset))
            .min()
    }

    fn finish(&mut self, give_up: bool) -> Parsed {
        if !give_up {
            return Parsed::nothing();
        }
        Parsed {
            calls: self.pending.drain(..).map(|held| held.call).collect(),
            skipped: 0,
        }
    }

    fn missed_line(&mut self) {
        self.unsure = true;
    }

    fn state(&self, at: u64) -> Option<String> {
        // Lost context is not saved: the next resume tries the replay again.
        // Nor is context a replay could correct, while one is still possible.
        if self.lost || self.thread.is_empty() || (self.unsure && at <= RESUME_FILE_BYTES) {
            return None;
        }
        let saved = if self.pending.is_empty() {
            SavedContext {
                at,
                thread: self.thread.clone(),
                cwd: self.cwd.clone(),
                version: self.version.clone(),
                model: self.model.clone(),
            }
        } else {
            // The cursor goes back to the held call's line, which may lie
            // before a turn that moved the directory since.
            let held = self
                .pending
                .iter()
                .find(|held| held.call.origin.is_some_and(|origin| origin.offset == at))?;
            SavedContext {
                at,
                thread: held.call.session_id.clone(),
                cwd: held.cwd.clone(),
                version: held.call.version.clone(),
                model: held.model.clone(),
            }
        };
        serde_json::to_string(&saved)
            .ok()
            .filter(|text| text.len() <= SAVED_CONTEXT_BYTES)
    }

    fn parse(&mut self, line: &str) -> Parsed {
        let Ok(head) = serde_json::from_str::<Head<'_>>(line) else {
            return Parsed::skipped();
        };
        let (Some(kind), Some(_)) = (head.kind.as_deref(), head.payload.as_ref()) else {
            return Parsed::skipped();
        };
        if !self.pending.is_empty() {
            self.note_time(head.timestamp.as_deref());
        }
        let mut parsed = match kind {
            "session_meta" | "turn_context" => {
                if let Some(record) = parse_value(line) {
                    self.note_context(kind, &record["payload"]);
                    let calls = if kind == "turn_context" {
                        self.turn_inputs(&record["payload"], head.timestamp.as_deref())
                    } else {
                        None
                    };
                    Parsed {
                        calls: calls.into_iter().collect(),
                        skipped: 0,
                    }
                } else {
                    Parsed::skipped()
                }
            }
            "response_item" => self.response_item(line, head.timestamp.as_deref()),
            "token_usage_record" => {
                if let Some(record) = parse_value(line) {
                    self.usage_in(&record["payload"], head.timestamp.as_deref())
                } else {
                    Parsed::skipped()
                }
            }
            other if INERT.contains(&other) => Parsed::nothing(),
            _ => Parsed::skipped(),
        };
        if !self.pending.is_empty() {
            parsed.calls.extend(self.expire());
        }
        parsed
    }
}

fn parse_value(line: &str) -> Option<serde_json::Value> {
    serde_json::from_str(line).ok()
}

/// Minimal view of a `response_item` envelope used to check `payload.type`
/// without allocating or retaining a potentially multi-megabyte `output`.
#[derive(Deserialize)]
struct PayloadKindEnvelope<'a> {
    #[serde(borrow)]
    payload: Option<PayloadKindOnly<'a>>,
}

#[derive(Deserialize)]
struct PayloadKindOnly<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
}

/// Streaming view of a `function_call_output` or `custom_tool_call_output`
/// envelope. Borrows `call_id` and classifies `output` on the fly without
/// retaining raw output text in memory.
#[derive(Deserialize)]
struct OutputEnvelope<'a> {
    #[serde(borrow)]
    payload: Option<OutputPayload<'a>>,
}

#[derive(Deserialize)]
struct OutputPayload<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    call_id: Option<Cow<'a, str>>,
    is_error: Option<bool>,
    #[serde(default)]
    output: OutputOutcome,
}

/// Outcome classified from a Codex tool output payload without retaining the
/// raw output text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct OutputOutcome {
    /// Exit status observed in structured metadata or Codex output headers.
    result: CallResult,
    /// True when the shell call yielded/backgrounded (e.g. `Process running
    /// with session ID ...` or timed out) rather than exiting cleanly.
    background: bool,
    /// True when `custom_tool_call_output` for `apply_patch` reported
    /// `"Success."` (never used to mark a `Bash` call succeeded).
    patch_success: bool,
}

impl OutputOutcome {
    fn from_exit_code(code: i64) -> Self {
        Self {
            result: if code == 0 {
                CallResult::Succeeded
            } else {
                CallResult::Errored
            },
            background: false,
            patch_success: false,
        }
    }

    fn merge(self, other: Self) -> Self {
        let background = self.background || other.background;
        let patch_success = self.patch_success || other.patch_success;
        let result = if background {
            CallResult::Unobserved
        } else {
            match (self.result, other.result) {
                (CallResult::Errored, _) | (_, CallResult::Errored) => CallResult::Errored,
                (CallResult::Succeeded, CallResult::Unobserved)
                | (CallResult::Unobserved, CallResult::Succeeded)
                | (CallResult::Succeeded, CallResult::Succeeded) => CallResult::Succeeded,
                (CallResult::Unobserved, CallResult::Unobserved) => CallResult::Unobserved,
            }
        };
        Self {
            result,
            background,
            patch_success,
        }
    }
}

/// Maximum number of header lines inspected before `Output:` when classifying
/// plain-text Codex shell outputs, so command stdout cannot spoof exit codes.
const MAX_OUTPUT_HEADER_LINES: usize = 16;

/// Classifies a Codex tool output string without allocating or retaining it.
fn classify_output_str(text: &str) -> OutputOutcome {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return OutputOutcome::default();
    }
    // Structured JSON stringified into `output` (older `shell` / `local_shell_call`
    // and some `apply_patch` outputs).
    if trimmed.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<OutputObject>(trimmed) {
            return parsed.into_outcome();
        }
    }
    if trimmed.starts_with("Success.") || trimmed.starts_with("Success\n") {
        return OutputOutcome {
            result: CallResult::Unobserved,
            background: false,
            patch_success: true,
        };
    }
    if trimmed.starts_with("exec_command failed:")
        || trimmed.starts_with("apply_patch verification failed:")
    {
        return OutputOutcome {
            result: CallResult::Errored,
            background: false,
            patch_success: false,
        };
    }

    let mut outcome = OutputOutcome::default();
    for line in trimmed.lines().take(MAX_OUTPUT_HEADER_LINES) {
        let line = line.trim();
        if line == "Output:" || line.starts_with("Output:") {
            break;
        }
        if let Some(rest) = line.strip_prefix("Process exited with code ") {
            if let Ok(code) = rest.trim().parse::<i64>() {
                return OutputOutcome::from_exit_code(code);
            }
        }
        if let Some(rest) = line.strip_prefix("Exit code:") {
            if let Ok(code) = rest.trim().parse::<i64>() {
                return OutputOutcome::from_exit_code(code);
            }
        }
        if line.starts_with("Process running with session ID ") {
            outcome.background = true;
            outcome.result = CallResult::Unobserved;
            return outcome;
        }
        let lower_timeout = line.len() <= 160
            && (contains_ascii_ci(line, "command timed out")
                || contains_ascii_ci(line, "timed out after"));
        if lower_timeout {
            outcome.background = true;
            outcome.result = CallResult::Unobserved;
            return outcome;
        }
    }
    outcome
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Streaming deserializer for JSON-object Codex tool outputs:
/// `{"output": "...", "metadata": {"exit_code": 0, ...}}` or
/// `{"exit_code": 0, "is_error": false, ...}`.
#[derive(Default)]
struct OutputObject {
    exit_code: Option<i64>,
    is_error: bool,
    has_session_id: bool,
    nested: OutputOutcome,
}

impl OutputObject {
    fn into_outcome(self) -> OutputOutcome {
        if self.is_error {
            return OutputOutcome {
                result: CallResult::Errored,
                background: false,
                patch_success: false,
            };
        }
        if let Some(code) = self.exit_code {
            return OutputOutcome::from_exit_code(code);
        }
        if self.has_session_id {
            return OutputOutcome {
                result: CallResult::Unobserved,
                background: true,
                patch_success: false,
            };
        }
        self.nested
    }
}

#[derive(Default)]
struct OutputMetadata {
    exit_code: Option<i64>,
    has_session_id: bool,
}

impl<'de> Deserialize<'de> for OutputMetadata {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MetaVisitor;
        impl<'de> serde::de::Visitor<'de> for MetaVisitor {
            type Value = OutputMetadata;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("tool output metadata")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut meta = OutputMetadata::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "exit_code" => {
                            meta.exit_code = map.next_value::<Option<i64>>().unwrap_or(None);
                        }
                        "session_id" => {
                            let present =
                                map.next_value::<Option<serde::de::IgnoredAny>>()?.is_some();
                            meta.has_session_id |= present;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(meta)
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OutputMetadata::default())
            }
        }
        deserializer.deserialize_any(MetaVisitor)
    }
}

impl<'de> Deserialize<'de> for OutputObject {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjVisitor;
        impl<'de> serde::de::Visitor<'de> for ObjVisitor {
            type Value = OutputObject;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a tool output object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut obj = OutputObject::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "exit_code" => {
                            obj.exit_code = map.next_value::<Option<i64>>().unwrap_or(None);
                        }
                        "metadata" => {
                            let meta = map.next_value::<OutputMetadata>()?;
                            if obj.exit_code.is_none() {
                                obj.exit_code = meta.exit_code;
                            }
                            obj.has_session_id |= meta.has_session_id;
                        }
                        "is_error" => {
                            obj.is_error |= map.next_value::<Option<bool>>()?.unwrap_or(false);
                        }
                        "error" => {
                            let err = map.next_value::<Option<NonEmptyError>>()?;
                            obj.is_error |= err.is_some_and(|e| e.0);
                        }
                        "session_id" => {
                            let present =
                                map.next_value::<Option<serde::de::IgnoredAny>>()?.is_some();
                            obj.has_session_id |= present;
                        }
                        "output" | "text" => {
                            let nested = map.next_value::<OutputOutcome>()?;
                            obj.nested = obj.nested.merge(nested);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(obj)
            }
        }
        deserializer.deserialize_map(ObjVisitor)
    }
}

/// True if an `"error"` JSON field holds a non-empty string, `true`, or an object.
struct NonEmptyError(bool);

impl<'de> Deserialize<'de> for NonEmptyError {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ErrVisitor;
        impl<'de> serde::de::Visitor<'de> for ErrVisitor {
            type Value = NonEmptyError;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an error field")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(NonEmptyError(v))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(NonEmptyError(!v.trim().is_empty()))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(NonEmptyError(false))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut any = false;
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {
                    any = true;
                }
                Ok(NonEmptyError(any))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut any = false;
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    any = true;
                }
                Ok(NonEmptyError(any))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(NonEmptyError(v != 0))
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(NonEmptyError(v != 0))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(NonEmptyError(v != 0.0))
            }
        }
        deserializer.deserialize_any(ErrVisitor)
    }
}

impl<'de> Deserialize<'de> for OutputOutcome {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OutcomeVisitor;
        impl<'de> serde::de::Visitor<'de> for OutcomeVisitor {
            type Value = OutputOutcome;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Codex tool output")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                Ok(classify_output_str(text))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = OutputOutcome::default();
                while let Some(item) = seq.next_element::<OutputOutcome>()? {
                    out = out.merge(item);
                }
                Ok(out)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                let obj =
                    OutputObject::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(obj.into_outcome())
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OutputOutcome::default())
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OutputOutcome::default())
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OutputOutcome::default())
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OutputOutcome::default())
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OutputOutcome::default())
            }
        }
        deserializer.deserialize_any(OutcomeVisitor)
    }
}

impl CodexParser {
    /// A parser that goes on at `start` from the [`SavedContext`] in `raw`.
    /// `None` when the text is not one, or was taken at another offset: the
    /// caller then replays the file.
    fn restore(raw: &str, start: u64) -> Option<Self> {
        let saved: SavedContext = serde_json::from_str(raw).ok()?;
        (start > 0 && saved.at == start && !saved.thread.is_empty()).then(|| Self {
            thread: saved.thread,
            cwd: saved.cwd,
            version: saved.version,
            model: saved.model,
            ..Self::default()
        })
    }

    /// Replays the context lines of the first `start` bytes, which a resumed read
    /// does not see: `session_meta` names the thread, and each `turn_context`
    /// moves the directory, so the one in force at `start` is the last before it.
    ///
    /// A line past [`RESUME_LINE_BYTES`] is skipped as the main reader skips it
    /// (it is a big tool output, counted when first read), unless its head says it
    /// is a context line: then the context is `lost`, as it is when the file
    /// cannot be read up to `start`.
    fn recover(&mut self, path: &Path, start: u64) {
        use std::io::{BufRead, Read};
        #[cfg(test)]
        RECOVERIES.with(|count| count.set(count.get() + 1));
        let Ok(file) = std::fs::File::open(path) else {
            self.lost = true;
            return;
        };
        let mut reader = std::io::BufReader::new(file.take(start));
        let mut line = Vec::new();
        let mut read = 0u64;
        while read < start {
            line.clear();
            let Ok(n) = reader
                .by_ref()
                .take(RESUME_LINE_BYTES)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if n == 0 {
                break;
            }
            read += n as u64;
            if line.last() != Some(&b'\n') && n as u64 >= RESUME_LINE_BYTES {
                let head = &line[..line.len().min(512)];
                let head = String::from_utf8_lossy(head);
                if head.contains("\"session_meta\"") || head.contains("\"turn_context\"") {
                    self.lost = true;
                    return;
                }
                // Skip the rest of the line without keeping it.
                let mut rest = Vec::new();
                loop {
                    rest.clear();
                    let Ok(m) = reader.by_ref().take(1 << 20).read_until(b'\n', &mut rest) else {
                        break;
                    };
                    read += m as u64;
                    if m == 0 || rest.last() == Some(&b'\n') {
                        break;
                    }
                }
                continue;
            }
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            if text.contains("\"session_meta\"") || text.contains("\"turn_context\"") {
                self.parse(text.trim_end_matches(['\n', '\r']));
            }
        }
        self.lost = self.lost || read < start;
    }

    fn note_context(&mut self, kind: &str, payload: &serde_json::Value) {
        if kind == "session_meta" {
            let thread = payload["id"]
                .as_str()
                .or_else(|| payload["session_id"].as_str());
            if let Some(thread) = thread {
                self.thread = thread.to_string();
            }
            if let Some(version) = payload["cli_version"].as_str() {
                self.version = version.to_string();
            }
        }
        if let Some(cwd) = payload["cwd"].as_str() {
            self.cwd = cwd.to_string();
        }
        if let Some(model) = payload["model"].as_str().filter(|m| !m.is_empty()) {
            self.model = Some(model.to_string());
        }
    }

    /// The model a `turn_context` names, as the input of its turn. A record that
    /// names no model or no turn, or cannot be placed, gives none.
    fn turn_inputs(
        &self,
        payload: &serde_json::Value,
        timestamp: Option<&str>,
    ) -> Option<ToolCall> {
        let model = payload["model"].as_str().filter(|m| !m.is_empty())?;
        let turn = payload["turn_id"].as_str().and_then(context::id_text)?;
        let ts_utc = timestamp.filter(|ts| !ts.is_empty())?;
        if self.thread.is_empty() || self.cwd.is_empty() || self.lost {
            return None;
        }
        // Not the line's own digest: the line can hold instructions, and a plain
        // hash of it could be tried against guesses of them.
        let origin = self
            .origin(super::transcript::CONTEXT_ORDINAL)
            .map(|origin| LineOrigin {
                digest: context::ids_digest(&[&turn, ts_utc]),
                ..origin
            });
        Some(ToolCall {
            session_id: self.thread.clone(),
            ts_utc: ts_utc.to_string(),
            version: self.version.clone(),
            cwd: self.cwd.clone(),
            origin,
            trace: Some(context::TraceRow::Inputs {
                line_id: turn,
                shown_by: "turn_context",
                inputs: vec![(InputKind::Model, context::Observed::Plain(model.into()))],
            }),
            ..ToolCall::default()
        })
    }

    /// One model response's token counts, from a `token_usage_record` envelope.
    ///
    /// Codex writes one per response, with the response's own `usage` beside the
    /// turn's and the thread's running totals; the `event_msg` `token_count`
    /// that follows each repeats the same counts and is not read, so a response
    /// is counted once. Only the numbers are taken. Codex's `input_tokens`
    /// includes the cached tokens, so the cached ones are taken out of `input`
    /// and reported as `cache_read`, which is how Claude's counts are shaped.
    /// A record that cannot be placed (no response id, thread, directory or
    /// time, or counts that are not numbers) is counted unread, not guessed at.
    fn usage_in(&self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let usage = &payload["usage"];
        let count = |key: &str| usage[key].as_u64();
        let response = payload["response_id"].as_str().filter(|id| !id.is_empty());
        let (Some(input), Some(output), Some(response), Some(ts_utc)) = (
            count("input_tokens"),
            count("output_tokens"),
            response,
            timestamp.filter(|ts| !ts.is_empty()),
        ) else {
            return Parsed::skipped();
        };
        if self.thread.is_empty() || self.cwd.is_empty() || self.lost {
            return Parsed::skipped();
        }
        let cached = count("cached_input_tokens").unwrap_or(0);
        Parsed {
            calls: vec![ToolCall {
                session_id: self.thread.clone(),
                ts_utc: ts_utc.to_string(),
                version: self.version.clone(),
                cwd: self.cwd.clone(),
                tool: super::transcript::USAGE_TOOL.to_string(),
                message_id: Some(response.to_string()),
                model: self.model.clone(),
                usage: Some(super::transcript::TokenUsage {
                    input: input.saturating_sub(cached),
                    output,
                    cache_read: cached,
                    cache_creation: count("cache_write_input_tokens").unwrap_or(0),
                    ..super::transcript::TokenUsage::default()
                }),
                ..ToolCall::default()
            }],
            skipped: 0,
        }
    }

    fn response_item(&mut self, line: &str, timestamp: Option<&str>) -> Parsed {
        let has_call = CALL_NEEDLES.iter().any(|needle| line.contains(needle));
        let has_output = OUTPUT_NEEDLES.iter().any(|needle| line.contains(needle));
        if !has_call && !has_output {
            return Parsed::nothing();
        }
        if has_output {
            if self.pending.is_empty() {
                if !has_call {
                    return Parsed::nothing();
                }
                // Check payload.type without materializing a potentially huge `output`.
                if let Ok(kind_env) = serde_json::from_str::<PayloadKindEnvelope<'_>>(line) {
                    if matches!(
                        kind_env.payload.as_ref().and_then(|p| p.kind.as_deref()),
                        Some("function_call_output" | "custom_tool_call_output")
                    ) {
                        return Parsed::nothing();
                    }
                }
            } else if let Ok(env) = serde_json::from_str::<OutputEnvelope<'_>>(line) {
                if let Some(payload) = env.payload {
                    if matches!(
                        payload.kind.as_deref(),
                        Some("function_call_output" | "custom_tool_call_output")
                    ) {
                        return self.output_in(payload, timestamp);
                    }
                }
            }
        }
        if !has_call {
            return Parsed::nothing();
        }
        let Some(record) = parse_value(line) else {
            return Parsed::skipped();
        };
        self.calls_in(&record["payload"], timestamp)
    }

    fn output_in(&mut self, payload: OutputPayload<'_>, timestamp: Option<&str>) -> Parsed {
        let Some(call_id) = payload.call_id.as_deref().filter(|id| !id.is_empty()) else {
            return Parsed::nothing();
        };
        let is_custom = payload.kind.as_deref() == Some("custom_tool_call_output");
        let at_ms = timestamp.and_then(crate::ledger::ids::parse_event_time);
        if let Some(at) = at_ms {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }

        // Drain every pending call that shares `call_id` (a multi-command
        // code-mode `exec` or multi-file `apply_patch` produces several rows
        // under one `call_id`), keeping arrival order.
        let mut matched = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].call.tool_use_id.as_deref() == Some(call_id) {
                if let Some(held) = self.pending.remove(i) {
                    matched.push(held);
                }
            } else {
                i += 1;
            }
        }
        if matched.is_empty() {
            return Parsed::nothing();
        }

        let mut outcome = payload.output;
        if payload.is_error == Some(true) {
            outcome.result = CallResult::Errored;
            outcome.background = false;
        }
        let multiple_bash = matched.iter().filter(|h| h.call.tool == "Bash").count() > 1;

        let mut out = Vec::with_capacity(matched.len());
        for Held {
            mut call,
            shared_output,
            ..
        } in matched
        {
            call.duration_ms = at_ms
                .zip(crate::ledger::ids::parse_event_time(&call.ts_utc))
                .and_then(|(done, began)| {
                    done.checked_sub(began)
                        .and_then(|span| i64::try_from(span).ok())
                });
            if call.tool == "Bash" {
                call.background |= outcome.background;
                if shared_output || multiple_bash || call.background {
                    // One outer output cannot prove each individual inner
                    // command succeeded, and a yielded/backgrounded call has
                    // not exited: fail closed.
                    call.result = CallResult::Unobserved;
                } else {
                    call.result = outcome.result;
                }
            } else {
                // `Edit` (`apply_patch`): an atomic patch succeeds or fails as
                // a whole; code-mode `shared_output` still fails closed.
                call.result = if shared_output {
                    CallResult::Unobserved
                } else if outcome.result != CallResult::Unobserved {
                    outcome.result
                } else if is_custom && outcome.patch_success {
                    CallResult::Succeeded
                } else {
                    CallResult::Unobserved
                };
            }
            out.push(call);
        }
        Parsed {
            calls: out,
            skipped: 0,
        }
    }

    fn origin(&self, ordinal: usize) -> Option<LineOrigin> {
        self.line.map(|(offset, digest)| LineOrigin {
            offset,
            ordinal,
            digest,
        })
    }

    fn note_time(&mut self, ts: Option<&str>) {
        if let Some(at) = ts.and_then(crate::ledger::ids::parse_event_time) {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }
    }

    /// Pending calls whose timestamp is too far behind the newest record to be
    /// waiting for an output any longer, plus any past [`MAX_PENDING`].
    fn expire(&mut self) -> Vec<ToolCall> {
        let mut out = Vec::new();
        while self.pending.len() > MAX_PENDING {
            out.extend(self.pending.pop_front().map(|held| held.call));
        }
        if let Some(newest) = self.newest_ms {
            let aged = |held: &Held| {
                crate::ledger::ids::parse_event_time(&held.call.ts_utc)
                    .is_some_and(|at| newest.saturating_sub(at) > PENDING_MAX_AGE_MS)
            };
            while self.pending.front().is_some_and(aged) {
                out.extend(self.pending.pop_front().map(|held| held.call));
            }
        }
        out
    }

    fn calls_in(&mut self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let Some(found) = scan_payload(payload) else {
            return Parsed::nothing();
        };
        if found.commands.is_empty() && found.patched.is_empty() && found.unread == 0 {
            return Parsed::nothing();
        }
        let mut parsed = Parsed {
            calls: Vec::new(),
            skipped: i64::try_from(found.unread).unwrap_or(i64::MAX),
        };
        let (Some(ts_utc), false, false) = (
            timestamp.filter(|ts| !ts.is_empty()),
            self.thread.is_empty() || self.lost,
            self.cwd.is_empty() || self.lost,
        ) else {
            // Without a time, a thread or a directory a call cannot be placed:
            // counted, as a Claude record without them is.
            parsed.skipped +=
                i64::try_from(found.commands.len() + found.patched.len()).unwrap_or(i64::MAX);
            return parsed;
        };
        self.note_time(Some(ts_utc));
        let call_id = payload["call_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let total = found.commands.len() + found.patched.len();
        let shared_output = found.code_mode && (total > 1 || found.unread > 0);
        let thread = self.thread.clone();
        let version = self.version.clone();
        let make_call = |tool: &str,
                         cwd: &str,
                         file_path: Option<String>,
                         command: Option<String>,
                         cwd_trusted: bool| ToolCall {
            session_id: thread.clone(),
            ts_utc: ts_utc.to_string(),
            version: version.clone(),
            cwd: cwd.to_string(),
            git_branch: None,
            tool: tool.to_string(),
            file_path,
            command,
            tool_use_id: call_id.clone(),
            cwd_trusted,
            ..ToolCall::default()
        };
        let mut built = Vec::with_capacity(total);
        for command in found.commands {
            // A relative workdir is relative to the turn's directory.
            let cwd = match command.workdir {
                Some(dir) if super::transcript::is_absolute_text(&dir) => dir,
                Some(dir) => format!("{}/{dir}", self.cwd.trim_end_matches('/')),
                None => self.cwd.clone(),
            };
            // Codex runs each single-command shell call in its explicit or
            // turn-level `cwd` rather than a persistent `cd` shell.
            let cwd_trusted = found.single_shell
                && !self.lost
                && !cwd.is_empty()
                && super::transcript::is_absolute_text(&cwd);
            built.push(make_call(
                "Bash",
                &cwd,
                None,
                Some(command.cmd),
                cwd_trusted,
            ));
        }
        for path in found.patched {
            let absolute = if super::transcript::is_absolute_text(&path) {
                path
            } else {
                format!("{}/{path}", self.cwd.trim_end_matches('/'))
            };
            built.push(make_call("Edit", &self.cwd, Some(absolute), None, false));
        }
        for (ordinal, mut call) in built.into_iter().enumerate() {
            call.origin = self.origin(ordinal);
            if call.tool_use_id.is_some() && call.origin.is_some() {
                self.pending.push_back(Held {
                    call,
                    shared_output,
                    cwd: self.cwd.clone(),
                    model: self.model.clone(),
                });
            } else {
                parsed.calls.push(call);
            }
        }
        parsed
    }
}

/// What a tool-call payload of a `response_item` holds; `None` for one that
/// cannot change anything.
///
/// The shapes are Codex's own (`codex-rs/protocol/src/models.rs`):
/// * `function_call` `exec_command`, `arguments` a JSON string
///   `{cmd, workdir?}` (`core/src/tools/handlers/unified_exec`, `shell_spec.rs`);
/// * `function_call` `shell`, `arguments` `{command: [argv], workdir?}`
///   (`ShellToolCallParams`);
/// * `local_shell_call`, `action` `{type: "exec", command: [argv],
///   working_directory?}` (`LocalShellExecAction`);
/// * `custom_tool_call` `apply_patch`, `input` the raw patch text
///   (`core/src/tools/handlers/apply_patch.rs`);
/// * `custom_tool_call` `exec`, code mode, `input` JavaScript: the calls [`js`]
///   reads, and one counted skip for each it cannot.
///
/// A call to a shell or patch tool in any other shape (or one of these that does
/// not parse) is counted unread. A call to a tool that changes nothing is not.
fn scan_payload(payload: &serde_json::Value) -> Option<Scanned> {
    let kind = payload["type"].as_str().unwrap_or_default();
    let name = payload["name"].as_str().unwrap_or_default();
    let unread = || Scanned {
        unread: 1,
        ..Scanned::default()
    };
    let one = |command: Option<Command>| match command {
        Some(command) => Scanned {
            commands: vec![command],
            single_shell: true,
            ..Scanned::default()
        },
        None => unread(),
    };
    match (kind, name) {
        ("custom_tool_call", "exec") => Some(match payload["input"].as_str() {
            Some(input) => {
                let program = js::scan(input, &js::LIMITS);
                for reason in &program.skips {
                    log::debug!("codex rollout: {reason}");
                }
                Scanned {
                    commands: program.commands,
                    patched: program.patched,
                    unread: program.skips.len(),
                    single_shell: false,
                    code_mode: true,
                }
            }
            None => unread(),
        }),
        ("custom_tool_call", "apply_patch") => Some(match payload["input"].as_str() {
            Some(input) => {
                let patched = patch_paths(input);
                let unread = usize::from(patched.is_empty());
                Scanned {
                    patched,
                    unread,
                    ..Scanned::default()
                }
            }
            None => unread(),
        }),
        ("function_call", "exec_command") => {
            let args = arguments(payload);
            let cmd = args.as_ref().and_then(|a| a["cmd"].as_str());
            Some(one(cmd.map(|cmd| Command {
                cmd: cmd.to_string(),
                workdir: args.as_ref().and_then(|a| text(&a["workdir"])),
            })))
        }
        ("function_call", "shell") => {
            let args = arguments(payload);
            let argv = args.as_ref().and_then(|a| argv(&a["command"]));
            Some(one(argv.map(|argv| Command {
                cmd: argv,
                workdir: args.as_ref().and_then(|a| text(&a["workdir"])),
            })))
        }
        ("local_shell_call", _) => {
            let action = &payload["action"];
            let exec = action["type"].as_str() == Some("exec");
            let argv = exec.then(|| argv(&action["command"])).flatten();
            Some(one(argv.map(|argv| Command {
                cmd: argv,
                workdir: text(&action["working_directory"]),
            })))
        }
        ("custom_tool_call" | "function_call", _)
            if ["exec_command", "shell", "apply_patch"]
                .iter()
                .any(|tool| name.contains(tool)) =>
        {
            Some(unread())
        }
        _ => None,
    }
}

/// The JSON a `function_call` carries in its `arguments` string.
fn arguments(payload: &serde_json::Value) -> Option<serde_json::Value> {
    serde_json::from_str(payload["arguments"].as_str()?).ok()
}

fn text(value: &serde_json::Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// An argv as the command line it ran: the script of a `bash -lc <script>`
/// style wrapper, otherwise the words joined by spaces. `None` unless it is a
/// non-empty array of strings.
fn argv(value: &serde_json::Value) -> Option<String> {
    let words: Vec<&str> = value
        .as_array()?
        .iter()
        .map(serde_json::Value::as_str)
        .collect::<Option<_>>()?;
    match words.as_slice() {
        [] => None,
        [_, flag, script] if matches!(*flag, "-c" | "-lc") => Some((*script).to_string()),
        words => Some(words.join(" ")),
    }
}

/// What one tool-call payload holds.
#[derive(Default)]
struct Scanned {
    commands: Vec<Command>,
    /// Paths named by patch headers, as written.
    patched: Vec<String>,
    /// Calls this build did not read, each counted once in `skipped_lines`.
    unread: usize,
    /// True for single-command shell tools (`exec_command`, `shell`,
    /// `local_shell_call`) whose directory is directly validated.
    single_shell: bool,
    /// True for code-mode `exec` JavaScript programs.
    code_mode: bool,
}

#[derive(Debug)]
struct Command {
    cmd: String,
    workdir: Option<String>,
}

/// The files a freeform patch names: its `*** Add File:` / `*** Update File:` /
/// `*** Delete File:` / `*** Move to:` header lines.
fn patch_paths(input: &str) -> Vec<String> {
    const HEADERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    input
        .split('\n')
        .filter_map(|line| {
            // Column 0: an indented ` *** Update File:` is a context line of the
            // patch (a line that already held those words), and `+*** …` an
            // added one.
            let rest = HEADERS.iter().find_map(|h| line.strip_prefix(h))?;
            let path = rest.trim();
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_headers_are_the_lines_that_start_with_them() {
        let patch = "*** Begin Patch\n*** Add File: a.rs\n+x\n*** Update File: /abs/b.rs\n*** Move to: c.rs\n *** Update File: context.rs\n+*** Add File: text.rs\n*** End Patch";
        assert_eq!(patch_paths(patch), vec!["a.rs", "/abs/b.rs", "c.rs"]);
    }

    fn exec_scanned(input: &str) -> Scanned {
        scan_payload(&serde_json::json!({
            "type": "custom_tool_call", "name": "exec", "input": input
        }))
        .unwrap()
    }

    #[test]
    fn a_code_mode_exec_yields_its_straight_line_literal_calls() {
        let scanned = exec_scanned(
            "await tools.exec_command({cmd:'ls', workdir:'sub'}); await tools.exec_command({cmd:'pwd'})",
        );
        let cmds: Vec<_> = scanned
            .commands
            .iter()
            .map(|c| (c.cmd.as_str(), c.workdir.as_deref()))
            .collect();
        assert_eq!(cmds, vec![("ls", Some("sub")), ("pwd", None)]);
        assert_eq!(scanned.unread, 0);
    }

    #[test]
    fn a_code_mode_exec_that_is_not_text_is_one_counted_skip() {
        let payload = serde_json::json!({"type": "custom_tool_call", "name": "exec", "input": 7});
        assert_eq!(scan_payload(&payload).unwrap().unread, 1);
    }

    const META: &str = r#"{"timestamp":"2026-09-01T12:00:00.000Z","type":"session_meta","payload":{"id":"T1","cwd":"/repo","cli_version":"0.149.1"}}"#;

    fn token_record(response: &str, usage: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-09-01T12:00:05.000Z","ordinal":5,"type":"token_usage_record","payload":{{"thread_id":"T1","response_id":"{response}","usage":{usage}}}}}"#
        )
    }

    const USAGE: &str = r#"{"input_tokens":28589,"cached_input_tokens":5888,"cache_write_input_tokens":3,"output_tokens":1259,"reasoning_output_tokens":86,"total_tokens":29848}"#;

    fn started() -> CodexParser {
        let mut parser = CodexParser::default();
        assert!(parser.parse(META).calls.is_empty());
        parser
    }

    #[test]
    fn a_response_is_one_usage_row_shaped_like_claudes_counts() {
        let parsed = started().parse(&token_record("resp_1", USAGE));
        assert_eq!(parsed.skipped, 0);
        assert_eq!(parsed.calls.len(), 1);
        let call = &parsed.calls[0];
        assert_eq!(call.action(), "session.usage");
        assert_eq!(call.session_id, "T1");
        assert_eq!(call.cwd, "/repo");
        assert_eq!(call.message_id.as_deref(), Some("resp_1"));
        // Codex's input includes the cached tokens; they are reported apart.
        assert_eq!(
            call.usage,
            Some(super::super::transcript::TokenUsage {
                input: 28589 - 5888,
                output: 1259,
                cache_read: 5888,
                cache_creation: 3,
                ..super::super::transcript::TokenUsage::default()
            })
        );
    }

    #[test]
    fn a_context_that_may_be_wrong_is_saved_only_where_no_replay_can_correct_it() {
        assert!(started().state(500).is_some());
        assert_eq!(CodexParser::default().state(500), None, "no session_meta");

        let mut lost = started();
        lost.lost = true;
        assert_eq!(lost.state(500), None);

        let mut missed = started();
        missed.missed_line();
        assert_eq!(missed.state(RESUME_FILE_BYTES), None);
        assert!(missed.state(RESUME_FILE_BYTES + 1).is_some());

        let mut bloated = started();
        bloated.cwd = "/r".repeat(SAVED_CONTEXT_BYTES);
        assert_eq!(bloated.state(500), None);
    }

    #[test]
    fn a_restored_parser_reads_on_with_the_model_and_only_at_its_own_offset() {
        let mut parser = started();
        parser.model = Some("gpt-test".to_string());
        let saved = parser.state(500).unwrap();
        assert!(CodexParser::restore(&saved, 499).is_none());
        let restored = CodexParser::restore(&saved, 500)
            .unwrap()
            .parse(&token_record("resp_1", USAGE));
        assert_eq!(restored.calls[0].model.as_deref(), Some("gpt-test"));
        assert_eq!(restored.calls[0].session_id, "T1");
        assert_eq!(restored.calls[0].cwd, "/repo");
    }

    #[test]
    fn a_usage_row_names_the_model_of_its_turn() {
        let mut parser = started();
        let turn = |model: &str| {
            format!(
                r#"{{"timestamp":"2026-09-01T12:00:01.000Z","type":"turn_context","payload":{{"cwd":"/repo","model":"{model}"}}}}"#
            )
        };
        // Nothing has named a model yet: absent, not guessed.
        let unnamed = parser.parse(&token_record("resp_1", USAGE));
        assert_eq!(unnamed.calls[0].model, None);
        for (response, model) in [("resp_2", "gpt-5.6-sol"), ("resp_3", "gpt-5.6-luna")] {
            assert!(parser.parse(&turn(model)).calls.is_empty());
            let parsed = parser.parse(&token_record(response, USAGE));
            assert_eq!(parsed.calls[0].model.as_deref(), Some(model));
        }
    }

    #[test]
    fn a_turn_context_names_its_model_and_nothing_else_it_holds() {
        let turn = |turn_id: &str, model: &str| {
            format!(
                r#"{{"timestamp":"2026-09-01T12:00:01.000Z","type":"turn_context","payload":{{{turn_id}"cwd":"/repo",{model}"user_instructions":"SYNTHETIC-INSTRUCTIONS"}}}}"#
            )
        };
        let id = r#""turn_id":"t1","#;
        let model = r#""model":"gpt-test","#;
        let mut parser = started();
        parser.locate(900, 7);
        let calls = parser.parse(&turn(id, model)).calls;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].action(), "session.context");
        assert_eq!(calls[0].object(), "t1");
        let Some(context::TraceRow::Inputs { inputs, .. }) = &calls[0].trace else {
            panic!("{calls:?}");
        };
        assert_eq!(
            inputs[..],
            [(
                InputKind::Model,
                context::Observed::Plain("gpt-test".into())
            )]
        );
        assert!(!format!("{calls:?}").contains("SYNTHETIC"));
        assert_ne!(calls[0].origin.unwrap().digest, 7, "not the line's digest");
        for line in [turn("", model), turn(id, "")] {
            assert!(parser.parse(&line).calls.is_empty(), "{line}");
        }
        assert!(CodexParser::default()
            .parse(&turn(id, model))
            .calls
            .is_empty());
    }

    #[test]
    fn the_event_that_repeats_a_responses_counts_is_not_counted_again() {
        let repeat = r#"{"timestamp":"2026-09-01T12:00:05.000Z","ordinal":6,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":28589,"output_tokens":1259},"last_token_usage":{"input_tokens":28589,"output_tokens":1259}}}}"#;
        let parsed = started().parse(repeat);
        assert!(parsed.calls.is_empty());
        assert_eq!(parsed.skipped, 0);
    }

    #[test]
    fn a_usage_record_that_cannot_be_placed_or_read_is_counted_and_never_guessed() {
        // Before any session_meta: no thread or directory to place it by.
        let unplaced = CodexParser::default().parse(&token_record("resp_1", USAGE));
        assert!(unplaced.calls.is_empty());
        assert_eq!(unplaced.skipped, 1);
        let mut parser = started();
        for bad in [
            token_record("resp_1", r#"{"input_tokens":"many","output_tokens":1}"#),
            token_record("resp_1", r#"{"output_tokens":1}"#),
            token_record("", USAGE),
        ] {
            let parsed = parser.parse(&bad);
            assert!(parsed.calls.is_empty(), "{bad}");
            assert_eq!(parsed.skipped, 1, "{bad}");
        }
    }

    #[test]
    fn output_classifier_handles_codex_shapes_and_resists_stdout_spoofing() {
        // Unified exec exit code 0 and non-zero.
        let ok = classify_output_str(
            "Chunk ID: 123\nWall time: 0.12 seconds\nProcess exited with code 0\nOutput:\nhi\n",
        );
        assert_eq!(ok.result, CallResult::Succeeded);
        assert!(!ok.background);

        let err = classify_output_str(
            "Chunk ID: 123\nWall time: 0.12 seconds\nProcess exited with code 1\nOutput:\nProcess exited with code 0\n",
        );
        assert_eq!(err.result, CallResult::Errored);
        assert!(!err.background);

        // `Exit code: N` header shape.
        assert_eq!(
            classify_output_str("Exit code: 0\nWall time: 0.1 seconds\nOutput:\n").result,
            CallResult::Succeeded
        );
        assert_eq!(
            classify_output_str("Exit code: 128\nWall time: 0.1 seconds\nOutput:\n").result,
            CallResult::Errored
        );

        // Stdout after `Output:` must not spoof exit code 0.
        let spoof = classify_output_str("Output:\nProcess exited with code 0\n");
        assert_eq!(spoof.result, CallResult::Unobserved);
        assert!(!spoof.background);

        // Yielded / backgrounded shell process without exit code.
        let yielded = classify_output_str(
            "Chunk ID: 123\nWall time: 1.0 seconds\nProcess running with session ID 42\nOutput:\nProcess exited with code 0\n",
        );
        assert_eq!(yielded.result, CallResult::Unobserved);
        assert!(yielded.background);

        // JSON-stringified output with metadata.exit_code.
        let json_ok =
            classify_output_str(r#"{"output":"done","metadata":{"exit_code":0,"duration":0.2}}"#);
        assert_eq!(json_ok.result, CallResult::Succeeded);
        let json_err = classify_output_str(r#"{"output":"fail","metadata":{"exit_code":2}}"#);
        assert_eq!(json_err.result, CallResult::Errored);

        // Unrecognized bare text fails closed.
        let bare = classify_output_str("ok");
        assert_eq!(bare.result, CallResult::Unobserved);
        assert!(!bare.background);
    }

    #[test]
    fn parser_correlates_pending_calls_and_expires_past_max_age() {
        let mut parser = started();
        parser.locate(100, 0x1111);
        let call_line = r#"{"timestamp":"2026-09-01T12:00:01.000Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"call_1","arguments":"{\"cmd\":\"git status\",\"workdir\":\"/repo\"}"}}"#;
        let first = parser.parse(call_line);
        assert!(first.calls.is_empty(), "held waiting for output");
        assert_eq!(parser.held_from(), Some(100));

        // Output arrives 2.5s later with exit code 0.
        parser.locate(250, 0x2222);
        let out_line = r#"{"timestamp":"2026-09-01T12:00:03.500Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"Chunk ID: 1\nWall time: 2.5 seconds\nProcess exited with code 0\nOutput:\n"}}"#;
        let second = parser.parse(out_line);
        assert_eq!(second.calls.len(), 1);
        let c = &second.calls[0];
        assert_eq!(c.result, CallResult::Succeeded);
        assert_eq!(c.duration_ms, Some(2_500));
        assert!(c.cwd_trusted);
        assert!(!c.background);
        assert_eq!(c.tool_use_id.as_deref(), Some("call_1"));
        assert_eq!(
            c.origin,
            Some(LineOrigin {
                offset: 100,
                ordinal: 0,
                digest: 0x1111,
            })
        );
        assert_eq!(parser.held_from(), None);

        // Unpaired call expires once a record arrives past PENDING_MAX_AGE_MS.
        parser.locate(400, 0x3333);
        let held = parser.parse(call_line);
        assert!(held.calls.is_empty());
        assert_eq!(parser.held_from(), Some(400));

        parser.locate(500, 0x4444);
        let later = r#"{"timestamp":"2026-09-01T12:20:00.000Z","type":"event_msg","payload":{"type":"task_started"}}"#;
        let expired = parser.parse(later);
        assert_eq!(expired.calls.len(), 1);
        assert_eq!(expired.calls[0].result, CallResult::Unobserved);
        assert_eq!(expired.calls[0].duration_ms, None);
        assert_eq!(parser.held_from(), None);
    }
}
