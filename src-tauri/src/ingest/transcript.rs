// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading agent transcripts, so provenance needs no agent to cooperate.
//!
//! Claude Code writes one JSONL file per session under
//! `~/.claude/projects/<slug>/`. Every assistant record carries `cwd`,
//! `gitBranch`, `sessionId`, `timestamp` and `version` at the top level, and
//! its `message.content` holds the tool calls the model made. That is enough to
//! say who changed what, and when, without the agent reporting anything about
//! itself — which is the point: attribution derived from observation is more
//! trustworthy than attribution an agent asserts.
//!
//! # Version gating
//!
//! `version` is recorded on every event. A transcript whose shape this build
//! does not recognise degrades to *unattributed* — it is never an error, and
//! never a guess. Measured across the real corpus this parser sees 17 distinct
//! schema versions, so the format does move.
//!
//! # What is deliberately not read
//!
//! Only tool *calls* are kept: the file paths and command lines an agent
//! actually executed. Model reasoning and assistant prose are never extracted.
//! The ledger records observable actions, not what an agent was thinking, and a
//! provenance store that quoted reasoning would be a very effective way to leak
//! the contents of every private repository it watched.
//!
//! Prompts, memory files, tool schemas and the system prompt are read to digest
//! them, and a failed result's first words are read to name the kind of failure
//! ([`super::context`]). None of that text leaves the line it was read on: a row
//! holds a keyed digest or a word from a closed list, never what was said.

use std::borrow::Cow;
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use super::context::{self, TraceRow};

/// How a call ended, as far as the transcript says.
///
/// A call is written when the model asks for it and its result is written
/// later, on another line. A call whose result this reader never saw (the
/// agent was killed, the result is still to come, the line was unreadable) is
/// [`CallResult::Unobserved`], which is not a success: the ledger's `outcome`
/// column has no "unknown" (it is `ok`, `failed` or `blocked`), so such a row
/// is `ok` there, as every transcript row has always been, and the difference
/// is that it carries no `detail_json.result`. A reader that wants to know
/// whether a call passed asks that key and not the column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallResult {
    /// No result line was read for this call.
    #[default]
    Unobserved,
    /// The result came back without the error flag.
    Succeeded,
    /// The result came back flagged as an error (`is_error`).
    Errored,
}

impl CallResult {
    /// The word `detail_json.result` carries; an unobserved call carries none.
    pub fn word(self) -> Option<&'static str> {
        match self {
            CallResult::Unobserved => None,
            CallResult::Succeeded => Some("ok"),
            CallResult::Errored => Some("error"),
        }
    }
}

/// The token counts of one model response, and nothing else the response said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    /// The part of `cache_creation` written to the one-hour cache, which costs
    /// more than the five-minute one.
    pub cache_creation_1h: u64,
    pub web_search_requests: u64,
}

/// Which transcript line a call came from, for the row's identity.
///
/// A call is written when its result is read, which is a later line than the
/// one that holds it, so the identity cannot be taken from the line being read.
/// It is the line that holds the call, as it always was: a row recorded before
/// results were paired keeps the identity it has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineOrigin {
    pub offset: u64,
    pub ordinal: usize,
    pub digest: u64,
}

/// One mutating tool call, attributed to a repository.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolCall {
    /// The session this came from, which is also the transcript's identity.
    pub session_id: String,
    /// ISO-8601, as the transcript recorded it.
    pub ts_utc: String,
    /// The agent's own version string, kept so a later reader can tell which
    /// parser shape produced this row.
    pub version: String,
    /// Working directory of the record. This is what attributes a `Bash` call,
    /// which carries no path of its own.
    pub cwd: String,
    pub git_branch: Option<String>,
    /// `Edit`, `Write`, `NotebookEdit`, `Bash`.
    pub tool: String,
    /// Absolute path for file tools; `None` for a command.
    pub file_path: Option<String>,
    /// The command line for `Bash`; `None` for a file tool.
    pub command: Option<String>,
    /// The id the agent gave the call, which its result names.
    #[serde(skip)]
    pub tool_use_id: Option<String>,
    /// What the call's result said; see [`CallResult`].
    #[serde(skip)]
    pub result: CallResult,
    /// Milliseconds from the call's record to its result's, when both were
    /// timed and the result came after. Never a guess: absent is "not known".
    #[serde(skip)]
    pub duration_ms: Option<i64>,
    /// The subagent whose transcript this line is in (`agent-<id>.jsonl`), or
    /// `None` for the session's own transcript. The session id of a subagent's
    /// line is its parent's, so this is what tells the two apart.
    #[serde(skip)]
    pub subagent_id: Option<String>,
    /// Where the call was read when that is not the line being read.
    #[serde(skip)]
    pub origin: Option<LineOrigin>,
    /// The model response a [`USAGE_TOOL`] row counts.
    #[serde(skip)]
    pub message_id: Option<String>,
    /// The model that gave the response a [`USAGE_TOOL`] row counts.
    #[serde(skip)]
    pub model: Option<String>,
    /// What a [`USAGE_TOOL`] row counted.
    #[serde(skip)]
    pub usage: Option<TokenUsage>,
    /// The call was moved to the background: its input said
    /// `run_in_background`, or its result was Claude Code's answer to a call
    /// that outlived its timeout (`toolUseResult.backgroundTaskId`). The result
    /// then says nothing of how the command ended, and `is_error: false` is
    /// only that the call was handed off.
    #[serde(skip)]
    pub background: bool,
    /// The call's own `timeout` input (milliseconds), when it set one.
    #[serde(skip)]
    pub timeout_ms: Option<u64>,
    /// Whether [`ToolCall::cwd`] is where the call ran. Claude Code writes every
    /// call of one assistant message with the directory the message *started*
    /// in, and a `cd` in an earlier call of the message carries over to the
    /// later ones without their recorded cwd changing. So only the first Bash
    /// call of a message (by position in the transcript, never by time) has a
    /// cwd that is known, and only when this file holds the message from its
    /// start: a resumed session's copy can hold a later call of a message
    /// without the earlier one that did the `cd`, so every earlier block of the
    /// message (`apiBlockIndex` 0 up to the call's own) must be in this file
    /// before the call. A record with no `apiBlockIndex` (older Claude Code)
    /// cannot show it. Absent, as for a call built any other way, it is not
    /// known.
    #[serde(skip)]
    pub cwd_trusted: bool,
    /// The host's id of the turn the line belongs to, when the line names one.
    #[serde(skip)]
    pub prompt_id: Option<String>,
    /// Set on a record that is not a call but something the line shows of one:
    /// its inputs, or that it failed. It shares [`ToolCall`] as the token
    /// counts do, so it is attributed, owned and written the same way.
    #[serde(skip)]
    pub trace: Option<TraceRow>,
}

/// Every ledger action a transcript call can become, and only those.
///
/// `session.spawn` shares the prefix but is GitPulse opening a terminal; a
/// reader asking "what came from transcripts" must match this list, not the
/// prefix.
pub const ACTIONS: [&str; 6] = [EDIT, COMMAND, USAGE, CONTEXT, TOOL_ERROR, TURN_ERROR];
const EDIT: &str = "session.edit";
const COMMAND: &str = "session.command";
/// One model response's token counts: numbers only, never what was said.
pub const USAGE: &str = "session.usage";
/// What one line showed of the inputs a step runs on: digests, never text.
pub const CONTEXT: &str = "session.context";
/// One failed tool result, of any tool: the kind of failure, never its text.
pub const TOOL_ERROR: &str = "session.tool_error";
/// One turn that ended because the request to the model failed (a rate limit,
/// say): the kind of failure, never the host's message.
pub const TURN_ERROR: &str = "session.turn_error";

/// The `tool` of a record that is a model response's token counts and not a
/// call. It shares [`ToolCall`] so it is attributed, owned and written by the
/// same machinery as the calls beside it.
pub const USAGE_TOOL: &str = "Usage";

/// A usage record's ordinal in its line's identity, which no call's can reach.
const USAGE_ORDINAL: usize = 1 << 20;
/// The ordinal of the inputs a line shows.
pub(super) const CONTEXT_ORDINAL: usize = 1 << 21;
/// The ordinal of a line's first failed result; the rest follow it.
const TOOL_ERROR_ORDINAL: usize = 1 << 22;
/// The ordinal of the failed turn a line reports.
const TURN_ERROR_ORDINAL: usize = 1 << 23;

/// The mark of an assistant line that the host wrote itself, in place of the
/// response it did not get.
const TURN_ERROR_TAG: &str = "\"isApiErrorMessage\":true";

impl ToolCall {
    /// The ledger action this call becomes.
    pub fn action(&self) -> &'static str {
        match (&self.trace, self.tool.as_str()) {
            (Some(TraceRow::Inputs { .. }), _) => CONTEXT,
            (Some(TraceRow::Failed(_)), _) => TOOL_ERROR,
            (Some(TraceRow::TurnFailed { .. }), _) => TURN_ERROR,
            (None, "Bash") => COMMAND,
            (None, USAGE_TOOL) => USAGE,
            (None, _) => EDIT,
        }
    }

    /// What the call acted on, for the ledger's `object`.
    pub fn object(&self) -> String {
        // A function of the line alone: a digest here would change with its key.
        match &self.trace {
            Some(TraceRow::Inputs { line_id, .. } | TraceRow::TurnFailed { line_id, .. }) => {
                return line_id.clone()
            }
            Some(TraceRow::Failed(_)) => return self.tool_use_id.clone().unwrap_or_default(),
            None => {}
        }
        self.file_path
            .clone()
            .or_else(|| self.command.clone())
            .or_else(|| self.message_id.clone())
            .unwrap_or_default()
    }
}

/// Tools that change something. A read is not provenance.
const MUTATING: [&str; 4] = ["Edit", "Write", "NotebookEdit", "Bash"];

/// Parses one transcript line, returning the mutating tool calls it holds.
///
/// A line this build cannot read yields nothing rather than an error: a
/// transcript is an *observation*, and a malformed or future-shaped record is a
/// gap in what we saw, not a failure of the thing being observed. The caller
/// counts skips so the gap is reportable.
pub fn parse_line(line: &str) -> Vec<ToolCall> {
    match parse_record(line) {
        LineOutcome::Calls(calls) => calls,
        LineOutcome::NoCalls | LineOutcome::Unreadable => Vec::new(),
    }
}

/// What one transcript line turned out to hold.
#[derive(Debug, Clone, PartialEq)]
pub enum LineOutcome {
    /// Readable, and holds no mutating tool call: not an assistant record, or
    /// an assistant record of prose and reads.
    NoCalls,
    /// Tagged as an assistant record but not JSON this build can read — the one
    /// outcome that is a gap worth counting.
    Unreadable,
    /// The mutating tool calls the record holds. Never empty.
    Calls(Vec<ToolCall>),
}

/// The tag the assistant records this parser reads carry, as Claude Code
/// writes it. Used only to decide whether an unreadable line is a gap worth
/// counting; a spaced spelling of it is not.
const ASSISTANT_TAG: &str = "\"type\":\"assistant\"";

#[cfg(test)]
thread_local! {
    /// JSON documents this thread has deserialized through [`parse_record`].
    pub(super) static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`parse_line`], saying *why* a line yielded nothing, so no caller has to
/// deserialize the line a second time to find out.
///
/// Most lines of a transcript are tool results and progress records that can
/// never hold a call, and most assistant lines are prose or reads. A line
/// that names no `"assistant"` and no `"tool_use"` cannot hold a call whether
/// or not it is well formed, so it is not built into a document: at most it is
/// validated, without allocating, when it claims to be an assistant record.
pub fn parse_record(line: &str) -> LineOutcome {
    let claims_assistant = line.contains(ASSISTANT_TAG);
    if !(line.contains("\"assistant\"") && line.contains("\"tool_use\"")) {
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + usize::from(claims_assistant)));
        return if claims_assistant && serde_json::from_str::<serde::de::IgnoredAny>(line).is_err() {
            LineOutcome::Unreadable
        } else {
            LineOutcome::NoCalls
        };
    }
    #[cfg(test)]
    PARSES.with(|parses| parses.set(parses.get() + 1));
    let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
        return if claims_assistant {
            LineOutcome::Unreadable
        } else {
            LineOutcome::NoCalls
        };
    };
    let calls = calls_in(&record);
    if calls.is_empty() {
        LineOutcome::NoCalls
    } else {
        LineOutcome::Calls(calls)
    }
}

/// The fields every record of a session carries, as a call with nothing else
/// filled in; `None` for a record that cannot be placed in the history.
///
/// Without a session or a time the row could not be placed at all, and without
/// a cwd a Bash call cannot be attributed. Recording it with blanks would put
/// an unattributable row in the ledger, so it is skipped and counted instead.
fn base_call(record: &serde_json::Value) -> Option<ToolCall> {
    let session_id = record["sessionId"].as_str().unwrap_or_default().to_string();
    let ts_utc = record["timestamp"].as_str().unwrap_or_default().to_string();
    if session_id.is_empty() || ts_utc.is_empty() {
        return None;
    }
    Some(ToolCall {
        session_id,
        ts_utc,
        version: record["version"].as_str().unwrap_or_default().to_string(),
        cwd: record["cwd"].as_str().unwrap_or_default().to_string(),
        git_branch: record["gitBranch"].as_str().map(str::to_string),
        ..ToolCall::default()
    })
}

fn calls_in(record: &serde_json::Value) -> Vec<ToolCall> {
    if record.get("type").and_then(|t| t.as_str()) != Some("assistant") {
        return Vec::new();
    }
    let Some(base) = base_call(record) else {
        return Vec::new();
    };

    let Some(blocks) = record["message"]["content"].as_array() else {
        return Vec::new();
    };

    let mut calls = Vec::new();
    for block in blocks {
        if block.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
            continue;
        }
        let Some(tool) = block.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        if !MUTATING.contains(&tool) {
            continue;
        }
        let input = &block["input"];
        calls.push(ToolCall {
            tool: tool.to_string(),
            tool_use_id: block
                .get("id")
                .and_then(|i| i.as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            file_path: input
                .get("file_path")
                .and_then(|p| p.as_str())
                .map(str::to_string),
            command: input
                .get("command")
                .and_then(|c| c.as_str())
                .map(str::to_string),
            // Anything but a plain `false` reads as backgrounded: the field is
            // the agent's, and an unfamiliar spelling of it must not read as a
            // call that ran to its end.
            timeout_ms: input.get("timeout").and_then(|t| t.as_u64()),
            background: input
                .get("run_in_background")
                .is_some_and(|flag| !flag.is_null() && flag.as_bool() != Some(false)),
            ..base.clone()
        });
    }
    calls
}

// ---------------------------------------------------------------------------
// Reading a whole transcript: results paired with their calls, and token counts.
// ---------------------------------------------------------------------------

/// The tag a tool-result block carries as Claude Code writes it. A result is a
/// block of a `user` record, so it is on the lines [`parse_record`] never reads.
const RESULT_TAG: &str = "\"type\":\"tool_result\"";

/// The most calls waiting for their result at once. A call pushed out by a
/// newer one is written unpaired, which the row says.
const MAX_PENDING: usize = 256;

/// How far (by the transcript's own clock) a newer record may be from a call
/// that has no result before the call is written without one. Above the longest
/// time a command is allowed to run, so a call still running is not given up
/// on; a call the agent never got a result for is not held for ever.
pub const PENDING_MAX_AGE_MS: u64 = 15 * 60 * 1000;

/// Messages remembered, per transcript read.
const MAX_SEEN_MESSAGES: usize = 256;

/// Response ids remembered as already counted, per transcript read.
const MAX_COUNTED: usize = 64;

/// Calls whose tool's name is remembered, per transcript read, so a failed
/// result can name its tool. A failure of a call further back names none.
const MAX_TOOL_NAMES: usize = 1024;
/// Longest tool name remembered.
const MAX_TOOL_NAME_BYTES: usize = 128;

/// A text field that other shapes of the record must not cost the whole record.
#[derive(Deserialize)]
#[serde(untagged)]
enum Loose<'a> {
    #[serde(borrow)]
    Text(Cow<'a, str>),
    Other(serde::de::IgnoredAny),
}

impl Loose<'_> {
    fn text(field: Option<&Self>) -> &str {
        match field {
            Some(Loose::Text(text)) => text,
            Some(Loose::Other(_)) | None => "",
        }
    }
}

/// A tool-result record, read for the fields of its head and the ids and error
/// flags of its blocks. `content` is the tool's output: it is looked at and not
/// kept (see [`OutputWords`]).
#[derive(Deserialize)]
struct ResultRecord<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    message: Option<ResultMessage<'a>>,
    /// The record's structured result, read only for whether it names a
    /// background task.
    #[serde(default, rename = "toolUseResult")]
    tool_use_result: Option<BackgroundMark>,
    #[serde(borrow, default, rename = "sessionId")]
    session_id: Option<Loose<'a>>,
    #[serde(borrow, default)]
    cwd: Option<Loose<'a>>,
    #[serde(borrow, default)]
    version: Option<Loose<'a>>,
    #[serde(borrow, default, rename = "gitBranch")]
    git_branch: Option<Loose<'a>>,
    #[serde(borrow, default, rename = "promptId")]
    prompt_id: Option<Loose<'a>>,
}

/// Claude Code's Bash timeout when a call sets none, in milliseconds.
const DEFAULT_BASH_TIMEOUT_MS: u64 = 120_000;

/// How far short of its timeout a call may answer and still read as having
/// been cut off by it, in milliseconds.
const TIMEOUT_MARGIN_MS: u64 = 1_000;

/// What a tool result's output is looked at for. Its first words, which
/// [`context::classify_error`] reads when the result is an error and which are
/// dropped with the record; and whether it says the call was handed off: Claude Code
/// writes "Command did not complete within its Ns timeout and was moved to the
/// background", "Command was moved to the background (ID: x) after running for
/// Ns" or "Command running in background with ID: x" in place of the command's
/// output, with `is_error: false`. In a subagent's transcript (`agent-*.jsonl`)
/// that is all it writes: there is no `toolUseResult`. Read off real
/// transcripts (versions 2.1.237 to 2.1.317); matched anywhere in the text, any
/// case, since partial output can come first. `Command timed out` is kept with
/// them: a result that says the command was cut short says nothing of what it
/// made. The output is walked without being kept, a string or the `text` of
/// each block of a list.
#[derive(Default)]
struct OutputWords {
    handed_off: bool,
    /// At most [`context::ERROR_HEAD_BYTES`].
    head: String,
}

impl OutputWords {
    fn add(&mut self, other: &Self) {
        self.handed_off |= other.handed_off;
        let left = context::ERROR_HEAD_BYTES.saturating_sub(self.head.len() + 1);
        if left > 0 && !other.head.is_empty() {
            if !self.head.is_empty() {
                self.head.push('\n');
            }
            self.head.push_str(context::head_of(&other.head, left));
        }
    }
}

/// The words [`OutputWords`] looks for, lowercase.
const HANDED_OFF_WORDS: [&str; 5] = [
    "did not complete within",
    "moved to the background",
    "running in background",
    "command timed out",
    "timed out after",
];

/// Whether `text` holds any of [`HANDED_OFF_WORDS`], in any case.
fn says_handed_off(text: &str) -> bool {
    let bytes = text.as_bytes();
    HANDED_OFF_WORDS.iter().any(|word| {
        let word = word.as_bytes();
        bytes
            .windows(word.len())
            .any(|window| window.eq_ignore_ascii_case(word))
    })
}

impl<'de> Deserialize<'de> for OutputWords {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Words;
        impl<'de> serde::de::Visitor<'de> for Words {
            type Value = OutputWords;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a tool's output")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                Ok(OutputWords {
                    handed_off: says_handed_off(text),
                    head: context::head_of(text, context::ERROR_HEAD_BYTES).to_string(),
                })
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut words = OutputWords::default();
                while let Some(block) = seq.next_element::<OutputWords>()? {
                    words.add(&block);
                }
                Ok(words)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut words = OutputWords::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "text" {
                        words.add(&map.next_value::<OutputWords>()?);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(words)
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OutputWords::default())
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OutputWords::default())
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OutputWords::default())
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OutputWords::default())
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OutputWords::default())
            }
        }
        deserializer.deserialize_any(Words)
    }
}

/// Whether a record's `toolUseResult` carries a `backgroundTaskId`: Claude
/// Code's answer to a call it moved to the background, whether the agent asked
/// (`run_in_background`) or the call outlived its timeout. Every other field,
/// and every other shape (the field is a string in some records), is skipped
/// unread: it holds the tool's whole output.
#[derive(Default)]
struct BackgroundMark(bool);

impl<'de> Deserialize<'de> for BackgroundMark {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Mark;
        impl<'de> serde::de::Visitor<'de> for Mark {
            type Value = BackgroundMark;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a tool result")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut named = false;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    named |= key == "backgroundTaskId";
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
                Ok(BackgroundMark(named))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(BackgroundMark(false))
            }

            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(BackgroundMark(false))
            }
        }
        deserializer.deserialize_any(Mark)
    }
}

#[derive(Deserialize)]
struct ResultMessage<'a> {
    #[serde(borrow)]
    content: Option<ResultBlocks<'a>>,
}

/// A message's `content` when it is a list of blocks; empty for anything else
/// (a prompt typed as plain text), which is skipped unread. A custom reader and
/// not an untagged enum, because that would buffer the whole of every tool
/// output before looking at it.
struct ResultBlocks<'a>(Vec<ResultBlock<'a>>);

impl<'de: 'a, 'a> Deserialize<'de> for ResultBlocks<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Blocks<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for Blocks<'a> {
            type Value = ResultBlocks<'a>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a message's content")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element::<ResultBlock<'a>>()? {
                    blocks.push(block);
                }
                Ok(ResultBlocks(blocks))
            }

            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ResultBlocks(Vec::new()))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(ResultBlocks(Vec::new()))
            }
        }
        deserializer.deserialize_any(Blocks(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
struct ResultBlock<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    tool_use_id: Option<Cow<'a, str>>,
    is_error: Option<bool>,
    /// The tool's output, read only for the words [`OutputWords`] looks for.
    #[serde(default)]
    content: OutputWords,
}

/// An assistant record read only for its response's identity and token counts.
#[derive(Deserialize)]
struct UsageRecord<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "sessionId")]
    session_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(borrow)]
    version: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "gitBranch")]
    git_branch: Option<Cow<'a, str>>,
    /// Which block of its API response the record holds (0, 1, 2...).
    #[serde(default, rename = "apiBlockIndex")]
    api_block_index: Option<u64>,
    message: Option<UsageMessage<'a>>,
}

#[derive(Deserialize)]
struct UsageMessage<'a> {
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    usage: Option<UsageWire>,
}

#[derive(Deserialize)]
struct UsageWire {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_creation: Option<CacheCreationWire>,
    server_tool_use: Option<ServerToolUseWire>,
}

/// `cache_creation_input_tokens` by how long the entry is kept.
#[derive(Deserialize)]
struct CacheCreationWire {
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct ServerToolUseWire {
    web_search_requests: Option<u64>,
}

impl UsageWire {
    /// `None` when the record counted nothing at all, which is not a response
    /// that used zero tokens.
    fn counts(&self) -> Option<TokenUsage> {
        if self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_creation_input_tokens.is_none()
        {
            return None;
        }
        Some(TokenUsage {
            input: self.input_tokens.unwrap_or(0),
            output: self.output_tokens.unwrap_or(0),
            cache_read: self.cache_read_input_tokens.unwrap_or(0),
            cache_creation: self.cache_creation_input_tokens.unwrap_or(0),
            cache_creation_1h: self
                .cache_creation
                .as_ref()
                .and_then(|c| c.ephemeral_1h_input_tokens)
                .unwrap_or(0),
            web_search_requests: self
                .server_tool_use
                .as_ref()
                .and_then(|s| s.web_search_requests)
                .unwrap_or(0),
        })
    }
}

/// A response whose records are still being read: Claude Code writes one record
/// per content block of a response, each repeating the response's usage.
struct OpenUsage {
    call: ToolCall,
}

/// A call waiting for its result, and where the response it came from began.
///
/// A response's tokens are identified by the first record of it this reader
/// saw, so a pass that starts in the middle of a response identifies them by
/// another line and counts them again. The cursor therefore waits for a call at
/// the start of its response, never at the call.
struct Held {
    call: ToolCall,
    response_from: u64,
}

/// Reads one transcript file's lines in order, pairing each call with its
/// result and counting each response's tokens once.
///
/// The row for a call is written when its result is read, so the reader holds a
/// call back until then. What it holds back must not be lost to a cursor that
/// moved past it, so [`Reader::held_from`] says the earliest line still owed, and
/// the pass leaves its cursor there. The lines between are read again next
/// time; every row's identity is its own line's, so a row already written is
/// refused rather than written twice.
///
/// Only block types, ids, error flags, numbers and the fields of a record's
/// head are kept. A result's `content` and the inputs a line shows are read for
/// what [`super::context`] makes of them and dropped; the prose of a response
/// and its reasoning are skipped unread.
pub struct Reader {
    subagent_id: Option<String>,
    line: Option<(u64, u64)>,
    pending: VecDeque<Held>,
    open_usage: Option<OpenUsage>,
    counted: VecDeque<String>,
    newest_ms: Option<u64>,
    /// The messages seen, newest last: which of their blocks this file holds
    /// and whether a Bash call has been seen in them. Bounded; messages arrive
    /// one after the other, so one that fell out is long over.
    messages: VecDeque<SeenMessage>,
    /// The id and tool of the newest calls read, for a failed result's row. Not
    /// saved with the cursor: after a resume the name is left out.
    tool_names: VecDeque<(String, String)>,
}

/// What a reader has seen of one assistant message.
struct SeenMessage {
    id: String,
    /// Bit `n` is set when the record with `apiBlockIndex` `n` was read.
    blocks: u64,
    bash: bool,
}

impl Reader {
    /// A reader for the transcript at `path`: `agent-<id>.jsonl` is a subagent's.
    pub fn for_path(path: &std::path::Path) -> Self {
        Reader::new(subagent_id_of(path))
    }

    pub fn new(subagent_id: Option<String>) -> Self {
        Reader {
            subagent_id,
            line: None,
            pending: VecDeque::new(),
            open_usage: None,
            counted: VecDeque::new(),
            newest_ms: None,
            messages: VecDeque::new(),
            tool_names: VecDeque::new(),
        }
    }

    /// The byte offset and content digest of the line [`Reader::read`] is about
    /// to be given.
    pub fn locate(&mut self, offset: u64, digest: u64) {
        self.line = Some((offset, digest));
    }

    /// The offset of the earliest line a call or a response still being read
    /// came from, taking a waiting call to be where its response began: the
    /// pass's cursor must not pass it.
    pub fn held_from(&self) -> Option<u64> {
        let calls = self.pending.iter().map(|held| held.response_from);
        let usage = self
            .open_usage
            .iter()
            .filter_map(|u| u.call.origin.map(|o| o.offset));
        calls.chain(usage).min()
    }

    /// The end of the file was reached. With `give_up`, everything held is
    /// written as it stands (calls without a result, the last response) because
    /// nothing more is coming; without it, nothing is, and it stays held.
    pub fn finish(&mut self, give_up: bool) -> Vec<ToolCall> {
        if !give_up {
            return Vec::new();
        }
        let mut out: Vec<ToolCall> = self.pending.drain(..).map(|held| held.call).collect();
        out.extend(self.close_usage());
        out
    }

    /// Reads one line.
    pub fn read(&mut self, line: &str) -> LineOutcome {
        if line.contains(RESULT_TAG) {
            return self.read_result(line);
        }
        let claims_assistant = line.contains(ASSISTANT_TAG);
        if !claims_assistant && context::may_show_input(line) {
            if let Some(outcome) = self.read_inputs(line) {
                return outcome;
            }
        }
        let holds_call = line.contains("\"assistant\"") && line.contains("\"tool_use\"");
        if !holds_call && !claims_assistant {
            return LineOutcome::NoCalls;
        }
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + 1));
        let mut out = Vec::new();
        if holds_call {
            let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
                return LineOutcome::Unreadable;
            };
            if record.get("type").and_then(|t| t.as_str()) != Some("assistant") {
                return LineOutcome::NoCalls;
            }
            let Some(base) = base_call(&record) else {
                return LineOutcome::NoCalls;
            };
            self.note_time(&base.ts_utc);
            let response_from = self.response_start(record["message"]["id"].as_str());
            let message_id = record["message"]["id"].as_str().filter(|id| !id.is_empty());
            let block = record["apiBlockIndex"].as_u64();
            self.note_tool_names(&record);
            for (ordinal, mut call) in calls_in(&record).into_iter().enumerate() {
                if call.tool == "Bash" {
                    call.cwd_trusted = self.first_bash_call_of(message_id, block);
                }
                call.subagent_id.clone_from(&self.subagent_id);
                call.origin = self.origin(ordinal);
                if let (Some(_), Some(origin), Some(response_from)) =
                    (&call.tool_use_id, call.origin, response_from)
                {
                    let response_from = response_from.min(origin.offset);
                    self.pending.push_back(Held {
                        call,
                        response_from,
                    });
                } else {
                    out.push(call);
                }
            }
            self.note_block(message_id, block);
            let message = &record["message"];
            let usage = &message["usage"];
            let counts = UsageWire {
                input_tokens: usage["input_tokens"].as_u64(),
                output_tokens: usage["output_tokens"].as_u64(),
                cache_read_input_tokens: usage["cache_read_input_tokens"].as_u64(),
                cache_creation_input_tokens: usage["cache_creation_input_tokens"].as_u64(),
                cache_creation: Some(CacheCreationWire {
                    ephemeral_1h_input_tokens: usage["cache_creation"]["ephemeral_1h_input_tokens"]
                        .as_u64(),
                }),
                server_tool_use: Some(ServerToolUseWire {
                    web_search_requests: usage["server_tool_use"]["web_search_requests"].as_u64(),
                }),
            }
            .counts();
            out.extend(self.note_usage(
                base,
                message["id"].as_str(),
                message["model"].as_str(),
                counts,
            ));
        } else {
            let Ok(record) = serde_json::from_str::<UsageRecord<'_>>(line) else {
                return LineOutcome::Unreadable;
            };
            if let (Some("assistant"), Some(session), Some(ts)) = (
                record.kind.as_deref(),
                record.session_id.as_deref().filter(|s| !s.is_empty()),
                record.timestamp.as_deref().filter(|t| !t.is_empty()),
            ) {
                let base = ToolCall {
                    session_id: session.to_string(),
                    ts_utc: ts.to_string(),
                    version: record.version.as_deref().unwrap_or_default().to_string(),
                    cwd: record.cwd.as_deref().unwrap_or_default().to_string(),
                    git_branch: record.git_branch.as_deref().map(str::to_string),
                    ..ToolCall::default()
                };
                self.note_time(ts);
                let message = record.message.as_ref();
                self.note_block(
                    message.and_then(|m| m.id.as_deref()),
                    record.api_block_index,
                );
                out.extend(
                    self.note_usage(
                        base,
                        message.and_then(|m| m.id.as_deref()),
                        message.and_then(|m| m.model.as_deref()),
                        message
                            .and_then(|m| m.usage.as_ref())
                            .and_then(UsageWire::counts),
                    ),
                );
            }
        }
        out.extend(self.turn_error(line));
        out.extend(self.expire());
        Self::outcome(out)
    }

    /// The record of a turn that ended on a failed request to the model. Its
    /// fields are read here and not with the usage above, where one of another
    /// type would cost the line its token counts.
    fn turn_error(&self, line: &str) -> Option<ToolCall> {
        if !line.contains(TURN_ERROR_TAG) {
            return None;
        }
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + 1));
        let record = serde_json::from_str::<serde_json::Value>(line).ok()?;
        if record["type"] != "assistant" || record["isApiErrorMessage"] != true {
            return None;
        }
        let base = base_call(&record)?;
        let line_id = record["uuid"].as_str().and_then(context::id_text)?;
        let class = context::turn_error_class(
            record["error"].as_str().unwrap_or_default(),
            record["apiErrorStatus"].as_u64(),
        );
        Some(ToolCall {
            subagent_id: self.subagent_id.clone(),
            origin: self.private_origin(TURN_ERROR_ORDINAL, &[&line_id, &base.ts_utc]),
            trace: Some(TraceRow::TurnFailed { line_id, class }),
            ..base
        })
    }

    /// The inputs a prompt or attachment line shows, as one record. `None` when
    /// the line is neither.
    fn read_inputs(&self, line: &str) -> Option<LineOutcome> {
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + 1));
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            return Some(LineOutcome::Unreadable);
        };
        if !matches!(record["type"].as_str(), Some("user" | "attachment")) {
            return None;
        }
        let shown = match context::inputs_of(&record) {
            Ok(Some(shown)) => shown,
            Ok(None) => return Some(LineOutcome::NoCalls),
            Err(context::UnknownShape) => return Some(LineOutcome::Unreadable),
        };
        // Without an id of its own the line cannot be named, so it is left out
        // as a record without a session or a time is.
        let (Some(base), Some(line_id)) = (
            base_call(&record),
            record["uuid"].as_str().and_then(context::id_text),
        ) else {
            return Some(LineOutcome::NoCalls);
        };
        let origin = self.private_origin(CONTEXT_ORDINAL, &[&line_id, &base.ts_utc]);
        Some(LineOutcome::Calls(vec![ToolCall {
            subagent_id: self.subagent_id.clone(),
            prompt_id: record["promptId"].as_str().and_then(context::id_text),
            origin,
            trace: Some(TraceRow::Inputs {
                line_id,
                shown_by: shown.by,
                inputs: shown.inputs,
            }),
            ..base
        }]))
    }

    /// [`Reader::origin`] for a line whose text must not be guessable from the
    /// row: the digest is of `ids`, which the row holds anyway, and not of the
    /// line, since a plain hash of a line can be tried against guesses of it.
    fn private_origin(&self, ordinal: usize, ids: &[&str]) -> Option<LineOrigin> {
        self.origin(ordinal).map(|origin| LineOrigin {
            digest: context::ids_digest(ids),
            ..origin
        })
    }

    /// Remembers the tool of every call in an assistant record.
    fn note_tool_names(&mut self, record: &serde_json::Value) {
        for block in record["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let (Some("tool_use"), Some(id), Some(name)) = (
                block["type"].as_str(),
                block["id"].as_str().and_then(context::id_text),
                block["name"].as_str().and_then(context::id_text),
            ) else {
                continue;
            };
            if name.len() > MAX_TOOL_NAME_BYTES {
                continue;
            }
            if self.tool_names.len() >= MAX_TOOL_NAMES {
                self.tool_names.pop_front();
            }
            self.tool_names.push_back((id, name));
        }
    }

    /// The record of one failed result: which call, of which tool if this reader
    /// saw it, and what kind of failure.
    fn failed_result(
        &self,
        base: &ToolCall,
        index: usize,
        id: &str,
        words: &OutputWords,
    ) -> Option<ToolCall> {
        let id = context::id_text(id)?;
        let tool = self
            .tool_names
            .iter()
            .rev()
            .find(|(seen, _)| *seen == id)
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        Some(ToolCall {
            tool,
            origin: self.private_origin(TOOL_ERROR_ORDINAL + index, &[&id, &base.ts_utc]),
            tool_use_id: Some(id),
            trace: Some(TraceRow::Failed(context::classify_error(&words.head))),
            ..base.clone()
        })
    }

    fn read_result(&mut self, line: &str) -> LineOutcome {
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + 1));
        let Ok(record) = serde_json::from_str::<ResultRecord<'_>>(line) else {
            return LineOutcome::NoCalls;
        };
        if record.kind.as_deref() != Some("user") {
            return LineOutcome::NoCalls;
        }
        let Some(ResultBlocks(blocks)) = record.message.and_then(|m| m.content) else {
            return LineOutcome::NoCalls;
        };
        let at_ms = record
            .timestamp
            .as_deref()
            .and_then(crate::ledger::ids::parse_event_time);
        if let Some(at) = at_ms {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }
        let (structured, background) = match &record.tool_use_result {
            Some(mark) => (true, mark.0),
            None => (false, false),
        };
        let prompt_id = context::id_text(Loose::text(record.prompt_id.as_ref()));
        let session_id = Loose::text(record.session_id.as_ref());
        let ts_utc = record.timestamp.as_deref().unwrap_or_default();
        // As `base_call`: a failure without a session or a time has no place.
        let base = (!session_id.is_empty() && !ts_utc.is_empty()).then(|| ToolCall {
            session_id: session_id.to_string(),
            ts_utc: ts_utc.to_string(),
            version: Loose::text(record.version.as_ref()).to_string(),
            cwd: Loose::text(record.cwd.as_ref()).to_string(),
            git_branch: Some(Loose::text(record.git_branch.as_ref()))
                .filter(|branch| !branch.is_empty())
                .map(str::to_string),
            subagent_id: self.subagent_id.clone(),
            prompt_id: prompt_id.clone(),
            ..ToolCall::default()
        });
        let mut out = Vec::new();
        let mut failed = Vec::new();
        for (index, block) in blocks.into_iter().enumerate() {
            if block.kind.as_deref() != Some("tool_result") {
                continue;
            }
            let Some(id) = block.tool_use_id.as_deref() else {
                continue;
            };
            if block.is_error == Some(true) {
                failed.extend(
                    base.as_ref()
                        .and_then(|base| self.failed_result(base, index, id, &block.content)),
                );
            }
            let Some(slot) = self
                .pending
                .iter()
                .position(|held| held.call.tool_use_id.as_deref() == Some(id))
            else {
                continue;
            };
            let Some(Held { mut call, .. }) = self.pending.remove(slot) else {
                continue;
            };
            call.prompt_id.clone_from(&prompt_id);
            call.result = if block.is_error == Some(true) {
                CallResult::Errored
            } else {
                CallResult::Succeeded
            };
            call.duration_ms = at_ms
                .zip(crate::ledger::ids::parse_event_time(&call.ts_utc))
                .and_then(|(done, began)| {
                    done.checked_sub(began)
                        .and_then(|span| i64::try_from(span).ok())
                });
            // A call handed off to the background answers `is_error: false`
            // and no more, so it is read as not finished when any of three
            // things says so (one record can answer several calls, and a
            // marker on it covers each):
            //  * a marker: the input's `run_in_background`, or a result that
            //    names a background task (`toolUseResult.backgroundTaskId`);
            //  * the output's words (see [`OutputWords`]), which a subagent's
            //    transcript carries without any `toolUseResult`;
            //  * its length, for a wording this does not know: a result with no
            //    `toolUseResult` that came back as late as the call's timeout
            //    (its own `timeout` input, else Claude Code's 120 s default)
            //    less a second, which is when a timed-out call is answered.
            // Every one of them costs a link at worst: a call read as handed
            // off is a candidate and never evidence.
            let timeout = call.timeout_ms.unwrap_or(DEFAULT_BASH_TIMEOUT_MS);
            let at_timeout = !structured
                && call
                    .duration_ms
                    .and_then(|ms| u64::try_from(ms).ok())
                    .is_some_and(|ms| ms >= timeout.saturating_sub(TIMEOUT_MARGIN_MS));
            call.background |= background || block.content.handed_off || at_timeout;
            out.push(call);
        }
        out.append(&mut failed);
        out.extend(self.expire());
        Self::outcome(out)
    }

    fn outcome(calls: Vec<ToolCall>) -> LineOutcome {
        if calls.is_empty() {
            LineOutcome::NoCalls
        } else {
            LineOutcome::Calls(calls)
        }
    }

    fn origin(&self, ordinal: usize) -> Option<LineOrigin> {
        self.line.map(|(offset, digest)| LineOrigin {
            offset,
            ordinal,
            digest,
        })
    }

    /// The offset of the first record of the response the line being read
    /// belongs to: the open response's own first record when this line
    /// continues it, else this line.
    fn response_start(&self, message_id: Option<&str>) -> Option<u64> {
        let own = self.line.map(|(offset, _)| offset)?;
        let open = self
            .open_usage
            .as_ref()
            .filter(|open| message_id.is_some() && open.call.message_id.as_deref() == message_id)
            .and_then(|open| open.call.origin.map(|o| o.offset));
        Some(open.map_or(own, |from| from.min(own)))
    }

    /// The record of `id` in the reader's memory, made if it is new.
    fn seen(&mut self, id: &str) -> &mut SeenMessage {
        match self.messages.iter().position(|seen| seen.id == id) {
            Some(at) => &mut self.messages[at],
            None => {
                if self.messages.len() >= MAX_SEEN_MESSAGES {
                    self.messages.pop_front();
                }
                self.messages.push_back(SeenMessage {
                    id: id.to_string(),
                    blocks: 0,
                    bash: false,
                });
                self.messages.back_mut().expect("just pushed")
            }
        }
    }

    /// Notes that the record of `message_id` with `apiBlockIndex` `block` was
    /// read.
    fn note_block(&mut self, message_id: Option<&str>, block: Option<u64>) {
        if let (Some(id), Some(block)) = (message_id, block.filter(|block| *block < 64)) {
            self.seen(id).blocks |= 1 << block;
        }
    }

    /// Whether a Bash call in the record of `message_id` with `apiBlockIndex`
    /// `block` is the first Bash call of its message that this reader has seen
    /// AND this file holds every block of the message before it, and notes the
    /// call and the block. A message with no id, a record with no (or an
    /// out-of-range) block index, and a gap in the blocks are all not known.
    fn first_bash_call_of(&mut self, message_id: Option<&str>, block: Option<u64>) -> bool {
        let Some(id) = message_id else {
            return false;
        };
        let known = block.filter(|block| *block < 64);
        let entry = self.seen(id);
        let earlier = known.map_or(0, |block| (1u64 << block) - 1);
        let trusted = !entry.bash && known.is_some() && entry.blocks & earlier == earlier;
        entry.bash = true;
        self.note_block(message_id, block);
        trusted
    }

    fn note_time(&mut self, ts: &str) {
        if let Some(at) = crate::ledger::ids::parse_event_time(ts) {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }
    }

    /// The calls whose record is too far behind the newest one to be waiting
    /// for a result any longer, and the oldest past the bound on how many wait.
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
            // Arrival order is time order inside one transcript; a call that is
            // out of order is held until its neighbours go, which only delays it.
            while self.pending.front().is_some_and(aged) {
                out.extend(self.pending.pop_front().map(|held| held.call));
            }
        }
        out
    }

    /// Takes in one record's counts. A response is written over several
    /// records that repeat its usage; it is written once, when the next
    /// response starts or the file ends, from the last of them.
    fn note_usage(
        &mut self,
        base: ToolCall,
        message_id: Option<&str>,
        model: Option<&str>,
        counts: Option<TokenUsage>,
    ) -> Vec<ToolCall> {
        let (Some(id), Some(counts)) = (message_id.filter(|id| !id.is_empty()), counts) else {
            return Vec::new();
        };
        if let Some(open) = &mut self.open_usage {
            if open.call.message_id.as_deref() == Some(id) {
                open.call.usage = Some(counts);
                return Vec::new();
            }
        }
        let closed = self.close_usage();
        if self.counted.iter().any(|seen| seen == id) {
            return closed.into_iter().collect();
        }
        let mut call = ToolCall {
            tool: USAGE_TOOL.to_string(),
            message_id: Some(id.to_string()),
            model: model.filter(|m| !m.is_empty()).map(str::to_string),
            usage: Some(counts),
            subagent_id: self.subagent_id.clone(),
            ..base
        };
        call.origin = self.origin(USAGE_ORDINAL);
        if call.origin.is_none() {
            return closed.into_iter().chain(Some(call)).collect();
        }
        self.open_usage = Some(OpenUsage { call });
        closed.into_iter().collect()
    }

    fn close_usage(&mut self) -> Option<ToolCall> {
        let open = self.open_usage.take()?;
        if let Some(id) = &open.call.message_id {
            if self.counted.len() >= MAX_COUNTED {
                self.counted.pop_front();
            }
            self.counted.push_back(id.clone());
        }
        Some(open.call)
    }
}

/// The subagent a transcript belongs to: the `<id>` of `agent-<id>.jsonl`.
pub fn subagent_id_of(path: &std::path::Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let id = stem.strip_prefix("agent-")?;
    (!id.is_empty()).then(|| id.to_string())
}

/// What a call is attributed by: a file tool's own absolute path, a command's
/// record `cwd`.
pub fn candidate_path(call: &ToolCall) -> &str {
    call.file_path.as_deref().unwrap_or(&call.cwd)
}

/// The root of `roots` that owns `call`: the deepest one its path lies under,
/// so a worktree nested in the repository takes its own calls and the
/// repository keeps only what is not under any worktree. Roots are ranked by
/// the number of components of the spelling that matched the path, normalised
/// (`.` and `..` folded, a Windows verbatim prefix stripped, separators unified,
/// a link root by its real spelling when that is what matched), so neither
/// `/repo/` nor `/repo/sub/..` outranks `/repo`, and a long link to a shallow
/// directory does not outrank a deeper root. Roots of equal depth that both
/// match name one directory, and the first listed wins. A path longer than
/// [`MAX_PATH_BYTES`] without its trailing separators is unattributable, not
/// read.
///
/// Containment is by whole components, so `/repo-other` is never under `/repo`.
/// What a path is compared with is decided once, when the [`RootSet`] is built
/// for a pass, and the comparison itself touches no file; see [`RootSet`] for
/// what that does and does not match.
pub fn attribution_root<'a>(call: &ToolCall, roots: &RootSet<'a>) -> Option<&'a str> {
    deepest_root(candidate_path(call), roots)
}

/// The deepest root of `roots` that `path` lies under; see [`attribution_root`].
pub fn deepest_root<'a>(path: &str, roots: &RootSet<'a>) -> Option<&'a str> {
    deepest_match(path, roots).map(|(_, raw)| raw)
}

/// The deepest root of `roots` that `path` lies under, with the number of
/// components of the spelling that matched. The match is by that spelling (as
/// written, real, case-folded or Windows), so the root's own text need not be a
/// prefix of `path`; the count is what says how much of `path` the root covers.
fn deepest_match<'a>(path: &str, roots: &RootSet<'a>) -> Option<(usize, &'a str)> {
    if !within_cap(path) {
        return None;
    }
    let path = PathForm::new(path);
    roots
        .roots
        .iter()
        .filter_map(|root| root.matched_depth(&path).map(|depth| (depth, root.raw)))
        .reduce(|best, found| if found.0 > best.0 { found } else { best })
}

/// Whether `path`, as a transcript's agent wrote it, names a place without
/// help from the directory it ran in. A leading `/` does everywhere. On Windows
/// a drive letter (`C:\repo`, `C:/repo`) or a UNC or verbatim prefix does too:
/// joining the turn's directory in front of one of those makes a path that
/// names nothing (`C:\repo/C:\repo/a.rs`). Off Windows such a spelling is a
/// relative name, as it is to the shell that wrote it.
pub fn is_absolute_text(path: &str) -> bool {
    is_absolute_as(path, cfg!(windows))
}

fn is_absolute_as(path: &str, windows: bool) -> bool {
    path.starts_with('/') || (windows && WindowsForm::of(path).is_some())
}

/// A path longer than this is never attributed, and a call whose `cwd` is
/// longer is never read as a removed worktree's.
const MAX_PATH_BYTES: usize = 4096;

/// Whether `path` is short enough to be read: at most [`MAX_PATH_BYTES`] without
/// its trailing separators. The one test for every path a call is attributed
/// by, so a call is never attributable by one reading and not by another.
fn within_cap(path: &str) -> bool {
    path.trim_end_matches(separator_of(path)).len() <= MAX_PATH_BYTES
}

/// The separator `path` is written with. `/` for everything but a Windows path
/// spelled with `\` throughout (`C:\repo\a`), which has no `/` in it: that is
/// what Windows tools write, and `\` is then its one separator. A path that
/// mixes the two keeps `/` as its separator, so its `\` stays a name character
/// and a `C:\repo/a` is read by no function here as one place spelled two ways.
fn separator_of(path: &str) -> char {
    if path.contains('\\') && !path.contains('/') && WindowsForm::of(path).is_some() {
        '\\'
    } else {
        '/'
    }
}

/// Where isolation worktrees live below a checkout, spelled with `/`.
const WORKTREES_DIR: &str = "/.claude/worktrees/";
/// The same, spelled with `\`, for a Windows cwd written with `\` throughout.
const WORKTREES_DIR_BACKSLASH: &str = "\\.claude\\worktrees\\";

/// A worktree that has been removed, found from a call's `cwd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Departed<'c, 'r> {
    /// The removed worktree: `<checkout>/.claude/worktrees/<name>`, exactly,
    /// borrowed from the call's cwd.
    pub root: &'c str,
    /// The deepest live root containing it, which hosts the row.
    pub host: &'r str,
}

/// The removed worktree `call` ran in, by its path alone.
///
/// GitPulse's isolation worktrees live at `<checkout>/.claude/worktrees/<name>`
/// and nowhere else, so a cwd under a live root that passes through that shape
/// at a name which is not itself a live root ran in a worktree that no longer
/// exists. The deepest such name wins, so `…/a/.claude/worktrees/b` is `b`
/// whether or not `a` is live. Nothing is read from disk: whether a directory
/// exists says nothing about whether it was a worktree (a branch switch deletes
/// plain directories, and a path can fail to stat for reasons other than being
/// gone), so a deleted plain subdirectory stays with the live root around it.
///
/// The call's own path must also lie under the removed worktree. A cwd with an
/// empty, `.` or `..` segment anywhere, a NUL, a Windows verbatim prefix
/// (`//?/`), or more than 4096 bytes is never read as departed, nor is one that
/// mixes `/` with `\` (see [`separator_of`]). A Windows cwd written with `\`
/// throughout (`C:\repo\.claude\worktrees\w`) is read the same way with `\` as
/// its separator, and its root is a slice of that text like any other.
///
/// The live root may have matched the cwd through another spelling (its real
/// path, its case-folded form, its Windows form), so the root's text is not a
/// prefix of the cwd. The cwd is cut after as many of its own components as the
/// matching spelling has, which those checks make the same count.
pub fn departed_root<'c, 'r>(call: &'c ToolCall, roots: &RootSet<'r>) -> Option<Departed<'c, 'r>> {
    let separator = separator_of(&call.cwd);
    let marker = if separator == '/' {
        WORKTREES_DIR
    } else {
        WORKTREES_DIR_BACKSLASH
    };
    let cwd = call.cwd.trim_end_matches(separator);
    // Almost every call: nothing below its root has the shape.
    if !within_cap(cwd) || !within_cap(candidate_path(call)) || !cwd.contains(marker) {
        return None;
    }
    let body = cwd.trim_start_matches(separator);
    let segments: Vec<&str> = body.split(separator).collect();
    let plain = |segment: &&str| {
        !matches!(*segment, "" | "." | "..") && !segment.contains(['\0', '\\', '/'])
    };
    let verbatim = cwd
        .strip_prefix(separator)
        .is_some_and(|rest| rest.starts_with(separator));
    if !segments.iter().all(plain) || (verbatim && segments[0] == "?") {
        return None;
    }
    let (depth, host) = deepest_match(cwd, roots)?;
    if depth > segments.len() {
        return None;
    }
    let (mut before_last, mut last) = ("", "");
    // Byte offset in `cwd` just past the segment read, always at a separator or
    // the end, so every slice below is on a character boundary.
    let mut end = cwd.len() - body.len();
    let mut deepest = None;
    for (index, segment) in segments.iter().enumerate() {
        end += segment.len() + usize::from(index > 0);
        if index < depth {
            continue;
        }
        if before_last == ".claude" && last == "worktrees" {
            deepest = Some(end);
        }
        (before_last, last) = (last, segment);
    }
    let root = &cwd[..deepest?];
    // A live checkout is the live root's, whatever it is called.
    let live = roots.is_live(root);
    (!live && under(candidate_path(call), root)).then_some(Departed { root, host })
}

/// Whether `path` has an empty, `.` or `..` component (a leading or trailing
/// separator does not count), which [`lexical`] resolves.
fn has_dot_components(path: &str) -> bool {
    let body = path.trim_prefix('/');
    let body = body.trim_suffix('/');
    !body.is_empty() && body.split('/').any(|c| matches!(c, "" | "." | ".."))
}

/// `path` with its `.`, `..` and empty components resolved by text alone, as the
/// shell would for a path with no symlinks in it; nothing is read from disk (a
/// symlink is the limitation the module documents). A `..` at the root of an
/// absolute path stays at the root; one before the start of a relative path is
/// kept, so the result is never mistaken for a path under an absolute root.
fn lexical(path: &str) -> std::borrow::Cow<'_, str> {
    if !has_dot_components(path) {
        return std::borrow::Cow::Borrowed(path);
    }
    let absolute = path.starts_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => match kept.last() {
                Some(last) if *last != ".." => {
                    kept.pop();
                }
                _ if absolute => {}
                _ => kept.push(".."),
            },
            other => kept.push(other),
        }
    }
    let joined = kept.join("/");
    std::borrow::Cow::Owned(if absolute {
        format!("/{joined}")
    } else {
        joined
    })
}

/// The roots one ingest pass attributes calls to, each prepared once.
///
/// Preparing is where the filesystem is asked, once per root per pass, and
/// nothing is asked afterwards, so a call is attributed by text alone and
/// nothing outlives the pass (a root re-pointed between passes is read again):
///
/// * the root as written, resolved lexically (`.`, `..`, empty components);
/// * its real spelling, when it exists and differs (`/var/x` is
///   `/private/var/x` on macOS, a linked root is its target), so a path written
///   either way is under it;
/// * whether its volume ignores case, probed by asking whether the deepest
///   component with an ASCII letter, in flipped case, is the same directory,
///   and never assumed from the OS; where it does, both sides compare with
///   Rust's lower-casing. A root with no letter in any component leaves the
///   volume unknown and compares exact-case. Limit: lower-casing is not what
///   APFS folds, so `ß`/`SS`, `İ`, `é` composed or decomposed and a final
///   sigma are false misses (never false matches), as byte-exact matching has
///   always missed them; folding them needs Unicode normalisation, a new
///   dependency and an owner decision;
/// * for a root spelled as a Windows path (a drive letter, `\\server\share`,
///   `//server/share`, `\\?\C:\`), its drive or share and the components below,
///   compared without case.
///
/// Not matched: a path that reaches a root only through a symlinked directory
/// in the path itself (`/link/f.rs` where `/link` points into the root). The
/// transcript's path is taken as written; resolving every line's path would ask
/// the filesystem once per call.
#[derive(Debug, Clone)]
pub struct RootSet<'a> {
    roots: Vec<PreparedRoot<'a>>,
}

#[derive(Debug, Clone)]
struct PreparedRoot<'a> {
    raw: &'a str,
    forms: Vec<RootForm>,
}

/// One way a root can be spelled, ready to compare with a path.
#[derive(Debug, Clone)]
enum RootForm {
    /// An absolute POSIX path, lexical, without a trailing `/`; lower case when
    /// `fold`, which is then how the path is compared too.
    Posix {
        text: String,
        fold: bool,
        /// Components in `text`: how deep this spelling is, for ranking.
        depth: usize,
    },
    /// A Windows path, lower case with `/` separators: the drive (`c:`) or the
    /// `//server/share`, and the absolute rest.
    Windows { form: WindowsForm, depth: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsForm {
    prefix: String,
    rest: String,
}

impl<'a> RootSet<'a> {
    /// Prepares `roots`, asking the filesystem about each that exists.
    pub fn new(roots: &[&'a str]) -> Self {
        RootSet {
            roots: roots
                .iter()
                .map(|&raw| PreparedRoot::new(raw, true))
                .collect(),
        }
    }

    /// The first `n` roots, already prepared: the filesystem is not asked again.
    pub fn first(&self, n: usize) -> RootSet<'a> {
        RootSet {
            roots: self.roots.iter().take(n).cloned().collect(),
        }
    }

    /// Whether `root` is one of the roots, as written but for trailing `/`.
    fn is_live(&self, root: &str) -> bool {
        self.roots
            .iter()
            .any(|live| live.raw.trim_end_matches('/') == root)
    }
}

impl<'a> PreparedRoot<'a> {
    /// `probe` asks the filesystem for the real spelling and the volume's case
    /// handling; without it the root is only its text.
    fn new(raw: &'a str, probe: bool) -> Self {
        let mut forms = Vec::new();
        if !raw.is_empty() {
            let lexical = lexical(raw);
            // A root is an absolute path. A relative one (or one that resolves
            // to nothing, like `.`) names no directory, so it owns nothing.
            if lexical.starts_with('/') {
                let text = lexical.trim_end_matches('/');
                let directory = if text.is_empty() { "/" } else { text };
                let real = if probe {
                    std::fs::canonicalize(directory).ok()
                } else {
                    None
                };
                let fold = real.as_deref().is_some_and(ignores_case);
                let real_text = real
                    .as_deref()
                    .and_then(std::path::Path::to_str)
                    .map(|real| real.trim_end_matches('/').to_string())
                    .filter(|real| real != text);
                let fold_text = |text: &str| {
                    if fold {
                        text.to_lowercase()
                    } else {
                        text.to_string()
                    }
                };
                forms.push(RootForm::Posix {
                    text: fold_text(text),
                    fold,
                    depth: components(text),
                });
                if let Some(real) = real_text {
                    forms.push(RootForm::Posix {
                        depth: components(&real),
                        text: fold_text(&real),
                        fold,
                    });
                }
            }
            if let Some(form) = WindowsForm::of(raw) {
                let depth = components(&form.prefix) + components(&form.rest);
                forms.push(RootForm::Windows { form, depth });
            }
        }
        PreparedRoot { raw, forms }
    }

    /// How deep the spelling that matches `path` is, or `None` when none does.
    /// A root with two matching spellings (as written and real) is as deep as
    /// the deeper.
    fn matched_depth(&self, path: &PathForm<'_>) -> Option<usize> {
        self.forms
            .iter()
            .filter_map(|form| match form {
                RootForm::Posix { text, fold, depth } => within(
                    if *fold {
                        path.lowered()
                    } else {
                        path.posix.as_ref()
                    },
                    text,
                )
                .then_some(*depth),
                RootForm::Windows { form, depth } => path
                    .windows
                    .as_ref()
                    .is_some_and(|path| {
                        path.prefix == form.prefix && within(&path.rest, &form.rest)
                    })
                    .then_some(*depth),
            })
            .max()
    }
}

/// A path read once for comparison with every root.
struct PathForm<'p> {
    posix: std::borrow::Cow<'p, str>,
    windows: Option<WindowsForm>,
    lowered: std::cell::OnceCell<String>,
}

impl<'p> PathForm<'p> {
    fn new(path: &'p str) -> Self {
        PathForm {
            posix: lexical(path),
            windows: WindowsForm::of(path),
            lowered: std::cell::OnceCell::new(),
        }
    }

    fn lowered(&self) -> &str {
        self.lowered.get_or_init(|| self.posix.to_lowercase())
    }
}

/// Whether `path` is `root` or lies below it, by whole components. `root` has no
/// trailing separator (the filesystem root is the empty string).
fn within(path: &str, root: &str) -> bool {
    path == root || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

impl WindowsForm {
    /// `path` as a Windows path, or `None` when it is not spelled as one: a
    /// drive letter and a separator (`C:\repo`, `c:/repo`), a UNC prefix
    /// (`\\server\share`, or `//server/share` as git and Node print it), or the
    /// extended-length forms of those (`\\?\C:\repo`, `\\?\UNC\server\share`).
    /// `\` separates and case does not matter. A path like `/a\b` is a POSIX path
    /// with a backslash in a name, and stays one; so does `//w1/f`, which is
    /// also read as UNC here and matches a Windows root only.
    ///
    /// `..` cannot leave its drive or its share: `\\srv\other\..\share` is a
    /// path inside `other`, not `\\srv\share`.
    fn of(path: &str) -> Option<WindowsForm> {
        let lowered = path.replace('\\', "/").to_lowercase();
        let text = if let Some(rest) = lowered.strip_prefix("//?/unc/") {
            format!("//{rest}")
        } else if let Some(rest) = lowered.strip_prefix("//?/") {
            rest.to_string()
        } else {
            lowered
        };
        let bytes = text.as_bytes();
        if bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
        {
            return Some(WindowsForm {
                prefix: text[..2].to_string(),
                rest: absolute_lexical(&text[2..]),
            });
        }
        let unc = text.strip_prefix("//")?.trim_start_matches('/');
        let (server, after) = unc.split_once('/').unwrap_or((unc, ""));
        if server.is_empty() {
            return None;
        }
        let after = after.trim_start_matches('/');
        let (share, rest) = after.split_once('/').unwrap_or((after, ""));
        if share.is_empty() {
            return Some(WindowsForm {
                prefix: format!("//{server}"),
                rest: String::new(),
            });
        }
        Some(WindowsForm {
            prefix: format!("//{server}/{share}"),
            rest: absolute_lexical(rest),
        })
    }
}

/// `text` (a `/`-separated absolute rest) with `.`, `..` and empty components
/// resolved, never climbing above its start; the empty rest is `/`.
fn absolute_lexical(text: &str) -> String {
    let rooted = format!("/{text}");
    let resolved = lexical(&rooted);
    // Windows ignores trailing dots and spaces in a component: `repo.` is
    // `repo`. (`.` and `..` are already folded; a component that is nothing but
    // dots and spaces is kept as written.)
    resolved
        .trim_end_matches('/')
        .split('/')
        .map(|part| match part.trim_end_matches(['.', ' ']) {
            "" => part,
            trimmed => trimmed,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// How many components `text` has (separated by `/`, empty ones not counted).
fn components(text: &str) -> usize {
    text.split('/').filter(|part| !part.is_empty()).count()
}

/// Whether `a` and `b` are one file or directory. `b` is not followed: a
/// symlink at `b` is an entry of its own, even when it points at `a` (a sibling
/// link `rEPO -> Repo` on a case-sensitive volume is not `Repo` in another case).
fn same_object(a: &std::path::Path, b: &std::path::Path) -> bool {
    if std::fs::symlink_metadata(b).map_or(true, |meta| meta.file_type().is_symlink()) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
    }
}

/// Whether the volume holding the directory `canonical` ignores case, asked of
/// the deepest component that has an ASCII letter: that component spelled with
/// the case of every letter flipped names the same directory. A root whose
/// components have no letters at all (`/1/2`) says nothing: the volume is
/// unknown and the comparison stays exact-case. The answer is the volume of the
/// component asked, which is the root's unless a mount lies between them.
fn ignores_case(canonical: &std::path::Path) -> bool {
    let mut here = canonical;
    while let (Some(parent), Some(name)) = (here.parent(), here.file_name()) {
        let name = name.to_string_lossy();
        let flipped: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        if flipped != name {
            return same_object(here, &parent.join(flipped));
        }
        here = parent;
    }
    false
}

/// Whether `path` lies under `root`, by whole components, by text alone: the
/// root as written, with no filesystem, case or link handling beyond what the
/// spelling says (a Windows-spelled pair compares without case).
fn under(path: &str, root: &str) -> bool {
    PreparedRoot::new(root, false)
        .matched_depth(&PathForm::new(path))
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `root` alone would own `call`.
    fn owned_by(call: &ToolCall, root: &str) -> bool {
        attribution_root(call, &RootSet::new(&[root])).is_some()
    }

    fn record(tool: &str, input: &str) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"2026-09-01T12:00:00.000Z",
                 "version":"2.1.241","cwd":"/repo","gitBranch":"main",
                 "message":{{"content":[{{"type":"tool_use","name":"{tool}","input":{input}}}]}}}}"#
        )
        .replace('\n', "")
    }

    #[test]
    fn a_windows_spelled_path_is_absolute_only_where_windows_spells_it() {
        for path in [
            r"C:\repo\a.rs",
            "c:/repo/a.rs",
            r"\\?\C:\repo",
            r"\\srv\share\a",
            "//srv/share/a",
            "/repo/a.rs",
        ] {
            assert!(is_absolute_as(path, true), "{path}");
        }
        for path in ["a.rs", "src/a.rs", "../a.rs", "C:repo", r"\rooted\no\drive"] {
            assert!(!is_absolute_as(path, true), "{path}");
        }
        // Off Windows `C:\repo` is a relative name; only `/` roots a path.
        assert!(!is_absolute_as(r"C:\repo\a.rs", false));
        assert!(!is_absolute_as("c:/repo/a.rs", false));
        assert!(is_absolute_as("/repo/a.rs", false));
    }

    #[test]
    fn parses_a_file_edit() {
        let calls = parse_line(&record("Edit", r#"{"file_path":"/repo/src/a.rs"}"#));
        assert_eq!(calls.len(), 1);
        let c = &calls[0];
        assert_eq!(c.tool, "Edit");
        assert_eq!(c.file_path.as_deref(), Some("/repo/src/a.rs"));
        assert_eq!(c.session_id, "S1");
        assert_eq!(c.git_branch.as_deref(), Some("main"));
        assert_eq!(c.action(), "session.edit");
    }

    #[test]
    fn parses_a_command_and_attributes_it_by_cwd() {
        // Bash carries no path. The record's own cwd is what makes it
        // attributable — 88% of mutating events in the real corpus are Bash.
        let calls = parse_line(&record("Bash", r#"{"command":"cargo test"}"#));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].command.as_deref(), Some("cargo test"));
        assert!(calls[0].file_path.is_none());
        assert_eq!(calls[0].action(), "session.command");
        assert!(owned_by(&calls[0], "/repo"));
    }

    #[test]
    fn ignores_reads_and_other_non_mutating_tools() {
        for tool in ["Read", "Grep", "Glob", "WebFetch", "TodoWrite"] {
            assert!(
                parse_line(&record(tool, r#"{"file_path":"/repo/a.rs"}"#)).is_empty(),
                "{tool} is not a mutation"
            );
        }
    }

    #[test]
    fn ignores_non_assistant_records() {
        for line in [
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"queue-operation","operation":"enqueue"}"#,
            r#"{"type":"summary"}"#,
        ] {
            assert!(parse_line(line).is_empty());
        }
    }

    #[test]
    fn an_unreadable_line_is_a_gap_not_a_failure() {
        // A transcript is an observation. A line this build cannot read means
        // we did not see something, which is different from an error — and
        // must never abort the rest of the file.
        assert!(parse_line("not json at all").is_empty());
        assert!(parse_line("").is_empty());
        assert!(parse_line(r#"{"type":"assistant"}"#).is_empty());
        assert!(parse_line(r#"{"type":"assistant","sessionId":"S1"}"#).is_empty());
    }

    #[test]
    fn a_record_without_identity_is_skipped_rather_than_half_attributed() {
        // No session or no timestamp means the row could not be placed in the
        // history. Recording it with blanks would put an unattributable event
        // in the ledger, which is worse than not recording it.
        let no_session =
            record("Edit", r#"{"file_path":"/repo/a.rs"}"#).replace(r#""sessionId":"S1","#, "");
        assert!(parse_line(&no_session).is_empty());
    }

    #[test]
    fn several_tool_calls_in_one_record_all_parse() {
        let line = r#"{"type":"assistant","sessionId":"S1","timestamp":"2026-09-01T12:00:00.000Z",
            "version":"2.1.241","cwd":"/repo","message":{"content":[
              {"type":"text","text":"working"},
              {"type":"tool_use","name":"Edit","input":{"file_path":"/repo/a.rs"}},
              {"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#
            .replace('\n', "");
        let calls = parse_line(&line);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].tool, "Edit");
        assert_eq!(calls[1].tool, "Bash");
    }

    #[test]
    fn attribution_is_by_path_for_files_and_cwd_for_commands() {
        let edit = &parse_line(&record("Edit", r#"{"file_path":"/other/x.rs"}"#))[0];
        // The file's own path wins: an agent can edit outside its cwd.
        assert!(!owned_by(edit, "/repo"));
        assert!(owned_by(edit, "/other"));

        let cmd = &parse_line(&record("Bash", r#"{"command":"ls"}"#))[0];
        assert!(owned_by(cmd, "/repo"));
        assert!(!owned_by(cmd, "/other"));
    }

    #[test]
    fn dot_components_are_resolved_by_text_before_a_path_is_compared() {
        // Each of these named `/w2/f` or somewhere else outside `/w1`.
        assert!(!under("/w1/../w2/f", "/w1"));
        assert!(under("/w1/../w2/f", "/w2"));
        assert!(under("/w1/./a/../b", "/w1"));
        assert!(!under("/w1/../../etc", "/w1"));
        assert!(!under("/w1/sub/../../w1x/f", "/w1"));
        assert!(under("/w1//a", "/w1"));
        // A `..` at the root stays at the root; a relative one that climbs out
        // of nothing is under no absolute root.
        assert!(under("/../w1/a", "/w1"));
        assert!(!under("../w1/a", "/w1"));
        // A root spelled with dots is the root it resolves to.
        assert!(under("/w2/f", "/w1/../w2"));
    }

    #[test]
    fn a_sibling_directory_is_not_the_repository() {
        // `/repo-other` must never attribute to `/repo`.
        let c = &parse_line(&record("Edit", r#"{"file_path":"/repo-other/a.rs"}"#))[0];
        assert!(!owned_by(c, "/repo"));
        assert!(under("/repo/a.rs", "/repo"));
        assert!(under("/repo/a.rs", "/repo/"));
        assert!(under("/repo", "/repo"));
        assert!(!under("/repo", ""));
        assert!(!under("", "/repo"));
    }

    #[test]
    fn a_worktree_under_the_repo_attributes_to_the_worktree_root() {
        // GitPulse opens worktrees as repositories, so both roots contain the
        // call and the deeper one owns it.
        let c = &parse_line(&record(
            "Edit",
            r#"{"file_path":"/repo/.claude/worktrees/wt/a.rs"}"#,
        ))[0];
        assert!(owned_by(c, "/repo"));
        assert!(owned_by(c, "/repo/.claude/worktrees/wt"));
        assert_eq!(
            attribution_root(c, &RootSet::new(&["/repo", "/repo/.claude/worktrees/wt"])),
            Some("/repo/.claude/worktrees/wt")
        );
        // Whatever the order roots are listed in.
        assert_eq!(
            attribution_root(c, &RootSet::new(&["/repo/.claude/worktrees/wt", "/repo"])),
            Some("/repo/.claude/worktrees/wt")
        );
    }

    fn edit_at(path: &str) -> ToolCall {
        parse_line(&record(
            "Edit",
            &serde_json::json!({ "file_path": path }).to_string(),
        ))
        .remove(0)
    }

    #[test]
    fn the_deepest_root_wins_whatever_its_spelling() {
        // A trailing separator must not make a shallower root look deeper.
        let c = edit_at("/repo/.claude/worktrees/wt/a.rs");
        assert_eq!(
            attribution_root(&c, &RootSet::new(&["/repo/", "/repo/.claude/worktrees/wt"])),
            Some("/repo/.claude/worktrees/wt")
        );
        let c = edit_at("/repo/a.rs");
        assert_eq!(
            attribution_root(&c, &RootSet::new(&["/repo/", "/repo"])),
            Some("/repo/")
        );
        // `/repo2` is a sibling of `/repo`, not a deeper or shallower root.
        let c = edit_at("/repo2/a.rs");
        assert_eq!(
            attribution_root(
                &c,
                &RootSet::new(&["/repo", "/repo2", "/repo/.claude/worktrees/wt"])
            ),
            Some("/repo2")
        );
        let c = edit_at("/repo/a.rs");
        assert_eq!(
            attribution_root(
                &c,
                &RootSet::new(&["/repo2", "/repo", "/repo/.claude/worktrees/wt"])
            ),
            Some("/repo")
        );
        // Under no root at all.
        assert_eq!(
            attribution_root(&edit_at("/other/a.rs"), &RootSet::new(&["/repo"])),
            None
        );
        assert_eq!(
            attribution_root(&edit_at("/repo/a.rs"), &RootSet::new(&[])),
            None
        );
    }

    #[test]
    fn roots_with_spaces_and_unicode_compare_bytewise() {
        let root = "/Users/b h/Café Ünï/repo";
        let wt = "/Users/b h/Café Ünï/repo/.claude/worktrees/ü wt";
        let c = edit_at(&format!("{wt}/a.rs"));
        assert_eq!(attribution_root(&c, &RootSet::new(&[root, wt])), Some(wt));
        let c = edit_at(&format!("{root}/a.rs"));
        assert_eq!(attribution_root(&c, &RootSet::new(&[root, wt])), Some(root));
        // A different normalization of the same text is a different root.
        let decomposed = "/Users/b h/Cafe\u{301} Ünï/repo/a.rs";
        assert_eq!(
            attribution_root(&edit_at(decomposed), &RootSet::new(&[root])),
            None
        );
    }

    fn command_in(cwd: &str, path: Option<&str>) -> ToolCall {
        ToolCall {
            session_id: "S".into(),
            ts_utc: "2026-09-01T12:00:00.000Z".into(),
            version: String::new(),
            cwd: cwd.into(),
            git_branch: None,
            tool: path.map_or("Bash", |_| "Edit").into(),
            file_path: path.map(str::to_string),
            command: path.is_none().then(|| "ls".to_string()),
            ..ToolCall::default()
        }
    }

    const REPO: &str = "/repo";
    const WT: &str = "/repo/.claude/worktrees/wt";

    fn departed<'a>(call: &ToolCall, roots: &[&'a str]) -> Option<(String, &'a str)> {
        departed_root(call, &RootSet::new(roots)).map(|d| (d.root.to_string(), d.host))
    }

    #[test]
    fn a_worktree_that_is_not_live_is_the_one_segment_name_under_worktrees() {
        // The cwd is deep inside the removed worktree; the root is the name.
        let call = command_in(
            &format!("{WT}/src-tauri/src"),
            Some(&format!("{WT}/src-tauri/a.rs")),
        );
        assert_eq!(departed(&call, &[REPO]), Some((WT.into(), REPO)));
        // Trailing separators change nothing.
        let call = command_in(&format!("{WT}/"), None);
        assert_eq!(departed(&call, &[REPO]), Some((WT.into(), REPO)));
        // A live worktree is not departed.
        let call = command_in(&format!("{WT}/src"), None);
        assert_eq!(departed(&call, &[REPO, WT]), None);
        assert_eq!(departed(&call, &[REPO, &format!("{WT}/")]), None);
    }

    #[test]
    fn a_plain_subdirectory_is_never_departed() {
        for cwd in [
            "/repo/src-tauri",
            "/repo/.claude",
            "/repo/.claude/worktrees",
            "/repo/.claude/other/x",
            "/repo/old_dir_removed_by_checkout",
            "/repo/worktrees/x",
        ] {
            assert_eq!(departed(&command_in(cwd, None), &[REPO]), None, "{cwd}");
        }
    }

    #[test]
    fn the_deepest_convention_match_wins() {
        let a = "/repo/.claude/worktrees/a";
        let b = "/repo/.claude/worktrees/a/.claude/worktrees/b";
        let call = command_in(&format!("{b}/src"), Some(&format!("{b}/src/x.rs")));
        // Neither live: b.
        assert_eq!(departed(&call, &[REPO]), Some((b.into(), REPO)));
        // a live, b gone: b, hosted by a.
        assert_eq!(departed(&call, &[REPO, a]), Some((b.into(), a)));
        // b live: nothing departed.
        assert_eq!(departed(&call, &[REPO, a, b]), None);
        // The call's own path must lie under the departed worktree.
        let call = command_in(&format!("{b}/src"), Some("/repo/src/x.rs"));
        assert_eq!(departed(&call, &[REPO]), None);
        // A cwd in a, with a edit in b's tree: a's.
        let call = command_in(&format!("{a}/src"), Some(&format!("{b}/x.rs")));
        assert_eq!(departed(&call, &[REPO]), Some((a.into(), REPO)));
    }

    #[test]
    fn a_cwd_under_no_live_root_is_nobodys() {
        let call = command_in("/repo-old/.claude/worktrees/x", None);
        assert_eq!(departed(&call, &[REPO]), None);
        assert_eq!(departed(&call, &[]), None);
    }

    #[test]
    fn a_hostile_cwd_is_never_departed() {
        let long = format!("/repo/.claude/worktrees/{}", "x".repeat(64 * 1024));
        for cwd in [
            "/repo/.claude/worktrees/../x",
            "/repo/.claude/worktrees/./x",
            "/repo/.claude/worktrees//x",
            "/repo/.claude/worktrees/a\0b",
            "/repo/../.claude/worktrees/x",
            long.as_str(),
        ] {
            assert_eq!(departed(&command_in(cwd, None), &[REPO]), None, "{cwd:.60}");
        }
    }

    /// A departed worktree under a root the cwd reaches by another spelling:
    /// the cwd is cut by its own components, never at the root's byte length.
    fn departed_in(cwd: &str, roots: &[&str]) -> Option<String> {
        let call = command_in(cwd, Some(&format!("{cwd}/a.rs")));
        departed_root(&call, &RootSet::new(roots)).map(|d| d.root.to_string())
    }

    #[cfg(unix)]
    #[test]
    fn a_root_matched_through_a_link_cuts_the_cwd_by_its_own_components() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let base = base.to_str().unwrap();
        // A long link to a short directory: the root's text is longer than the
        // part of the cwd it covers (this sliced past the cwd's end).
        let short = format!("{base}/r");
        std::fs::create_dir(&short).unwrap();
        let long_link = format!("{base}/{}", "a-long-link-name-".repeat(6));
        std::os::unix::fs::symlink(&short, &long_link).unwrap();
        let wt = format!("{short}/.claude/worktrees/w");
        assert_eq!(departed_in(&wt, &[&long_link]), Some(wt.clone()));
        // A short link to a long directory: the root's text is shorter (this
        // cut inside a name and invented a root).
        let long = format!("{base}/{}", "a-long-real-name-".repeat(6));
        std::fs::create_dir(&long).unwrap();
        let short_link = format!("{base}/l");
        std::os::unix::fs::symlink(&long, &short_link).unwrap();
        let wt = format!("{long}/.claude/worktrees/abcdefg");
        assert_eq!(
            departed_in(&format!("{wt}/src"), &[&short_link]),
            Some(wt.clone())
        );
        // The worktree spelled through the link is still found as written.
        let via_link = format!("{short_link}/.claude/worktrees/abcdefg");
        assert_eq!(
            departed_in(&via_link, &[&short_link]),
            Some(via_link.clone())
        );
    }

    /// macOS's temporary directory is under `/var`, a link to `/private/var`.
    #[test]
    fn a_root_written_through_var_owns_a_cwd_written_through_private_var() {
        let tmp = tempfile::tempdir().unwrap();
        let written = tmp.path().join("repo");
        std::fs::create_dir(&written).unwrap();
        let real = crate::test_support::canonical_slash_path(&written).unwrap();
        let (written, real) = (written.to_str().unwrap(), real.to_str().unwrap());
        if written == real {
            eprintln!("skipped: {written} is already its real spelling");
            return;
        }
        let wt = format!("{real}/.claude/worktrees/abcdefg");
        assert_eq!(departed_in(&format!("{wt}/src"), &[written]), Some(wt));
    }

    #[test]
    fn a_case_folded_match_never_slices_inside_a_character() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = crate::test_support::canonical_slash_path(tmp.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let root = format!("{parent}/Kx");
        std::fs::create_dir(&root).unwrap();
        if !ignores_case(std::path::Path::new(&root)) {
            eprintln!("skipped: {root} is on a volume that keeps case");
            return;
        }
        // U+212A KELVIN SIGN lower-cases to `k` but is three bytes long.
        let wt = format!("{parent}/\u{212A}x/.claude/worktrees/gone");
        assert_eq!(departed_in(&wt, &[&root]), Some(wt.clone()));
        let wt = format!("{parent}/KX/.claude/worktrees/gone");
        assert_eq!(departed_in(&wt, &[&root]), Some(wt.clone()));
    }

    #[test]
    fn a_root_written_with_dot_dot_is_cut_by_what_it_resolves_to() {
        let root = format!("/r/{}/..", "x".repeat(40));
        let wt = "/r/.claude/worktrees/w";
        assert_eq!(departed_in(wt, &[&root]), Some(wt.to_string()));
        assert_eq!(
            departed_in("/r/.claude/worktrees/\u{e9}t\u{e9}", &[&root]),
            Some("/r/.claude/worktrees/\u{e9}t\u{e9}".to_string())
        );
        // A cwd with `..` anywhere is not read as departed, before the root too.
        for cwd in [
            "/x/../r/.claude/worktrees/w",
            "/r/a/../.claude/worktrees/w",
            "/./r/.claude/worktrees/w",
        ] {
            assert_eq!(departed_in(cwd, &["/r"]), None, "{cwd}");
        }
    }

    #[test]
    fn a_windows_root_cuts_a_forward_slash_cwd_by_components() {
        let wt = "c:/repo/.claude/worktrees/w";
        assert_eq!(departed_in(wt, &[r"C:\Repo"]), Some(wt.to_string()));
        assert_eq!(departed_in(wt, &[r"\\?\C:\REPO\"]), Some(wt.to_string()));
        let unc = "//srv/share/repo/.claude/worktrees/w";
        assert_eq!(
            departed_in(unc, &[r"\\SRV\Share\Repo"]),
            Some(unc.to_string())
        );
        // A verbatim or backslashed cwd is never read as departed.
        for cwd in [
            "//?/c:/repo/.claude/worktrees/w",
            r"c:\repo/.claude/worktrees/w",
            r"c:/repo/.claude/worktrees/w\x",
        ] {
            assert_eq!(departed_in(cwd, &[r"C:\Repo"]), None, "{cwd}");
        }
    }

    /// What Claude Code on Windows writes: `\` throughout, no `/` anywhere. It
    /// is cut by components exactly as the forward-slash spelling is, whatever
    /// the case or the prefix of the root that matched it.
    #[test]
    fn a_pure_backslash_windows_cwd_is_cut_by_components_like_a_forward_slash_one() {
        let wt = r"C:\Repo\.claude\worktrees\w";
        assert_eq!(departed_in(wt, &[r"C:\Repo"]), Some(wt.to_string()));
        // Below the worktree, the cut is still at the worktree.
        let below = r"C:\Repo\.claude\worktrees\w\src\deep";
        assert_eq!(departed_in(below, &[r"C:\Repo"]), Some(wt.to_string()));
        // Trailing separators, a lower-case spelling of the root, a verbatim root.
        let trailing = format!(r"{wt}\");
        assert_eq!(departed_in(&trailing, &[r"c:\repo"]), Some(wt.to_string()));
        assert_eq!(departed_in(wt, &[r"\\?\C:\REPO\"]), Some(wt.to_string()));
        let unc = r"\\srv\share\repo\.claude\worktrees\w";
        assert_eq!(
            departed_in(unc, &[r"\\SRV\Share\Repo"]),
            Some(unc.to_string())
        );
        // A call that names its file with `\` too is read the same way.
        let call = command_in(wt, Some(r"C:\Repo\.claude\worktrees\w\a.rs"));
        assert_eq!(
            departed_root(&call, &RootSet::new(&[r"C:\Repo"])).map(|d| d.root),
            Some(wt)
        );
        // A live worktree of that name is not departed, and a path that is not
        // under the worktree it names is not read as one.
        assert_eq!(departed_in(wt, &[r"C:\Repo", wt]), None);
        let elsewhere = command_in(wt, Some(r"C:\Other\a.rs"));
        assert_eq!(
            departed_root(&elsewhere, &RootSet::new(&[r"C:\Repo"])),
            None
        );
        // A cwd with an empty, `.` or `..` segment, or a verbatim prefix, never is.
        for cwd in [
            r"C:\Repo\..\Repo\.claude\worktrees\w",
            r"C:\Repo\.\.claude\worktrees\w",
            r"C:\Repo\\.claude\worktrees\w",
            r"\\?\C:\Repo\.claude\worktrees\w",
        ] {
            assert_eq!(departed_in(cwd, &[r"C:\Repo"]), None, "{cwd}");
        }
        // Off a Windows spelling a backslash is a name character.
        assert_eq!(
            departed_in(r"\rooted\.claude\worktrees\w", &[r"\rooted"]),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_sibling_link_in_flipped_case_does_not_make_a_volume_ignore_case() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("Repo");
        std::fs::create_dir(&repo).unwrap();
        if std::os::unix::fs::symlink(&repo, base.join("rEPO")).is_err() {
            eprintln!("skipped: {} ignores case, so rEPO is Repo", base.display());
            return;
        }
        assert!(!ignores_case(&repo));
    }

    #[test]
    fn a_hundred_thousand_distinct_cwds_are_pure_string_work() {
        for i in 0..100_000 {
            let cwd = format!("/repo/.claude/worktrees/gone{i}/src");
            let call = command_in(&cwd, Some(&format!("{cwd}/a.rs")));
            let d = departed_root(&call, &RootSet::new(&[REPO])).unwrap();
            assert_eq!(
                d.root.len(),
                "/repo/.claude/worktrees/gone".len() + i.to_string().len()
            );
        }
    }

    fn parses_for(line: &str) -> (LineOutcome, usize) {
        let before = PARSES.with(std::cell::Cell::get);
        let outcome = parse_record(line);
        (outcome, PARSES.with(std::cell::Cell::get) - before)
    }

    const PROSE: &str = r#"{"type":"assistant","sessionId":"S1","timestamp":"2026-09-01T12:00:00.000Z","message":{"content":[{"type":"text","text":"done"}]}}"#;
    const TOOL_RESULT: &str =
        r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#;
    const BROKEN: &str = r#"{"type":"assistant", this is not json}"#;

    /// A line is deserialized at most once, whatever it turns out to hold. A
    /// prose-only assistant line used to be parsed by `parse_line` and again by
    /// the caller, which parsed it just to learn it was readable.
    #[test]
    fn no_line_is_deserialized_twice() {
        let edit = record("Edit", r#"{"file_path":"/repo/a.rs"}"#);
        for line in [edit.as_str(), PROSE, TOOL_RESULT, BROKEN, ""] {
            let (_, parses) = parses_for(line);
            assert!(parses <= 1, "{parses} parses of {line}");
        }
    }

    #[test]
    fn a_line_that_cannot_hold_a_call_is_never_built_into_a_document() {
        // A tool result is the bulk of a transcript's bytes. It is neither an
        // assistant record nor a `tool_use`, so nothing is deserialized.
        assert_eq!(parses_for(TOOL_RESULT), (LineOutcome::NoCalls, 0));
    }

    #[test]
    fn failure_is_reported_distinctly_from_having_no_calls() {
        assert_eq!(parse_record(BROKEN), LineOutcome::Unreadable);
        assert_eq!(parse_record(PROSE), LineOutcome::NoCalls);
        // Broken, but not tagged as an assistant record: not a gap worth
        // counting, exactly as before.
        assert_eq!(parse_record("not json at all"), LineOutcome::NoCalls);
        // A call-bearing line that is truncated mid-record.
        let edit = record("Edit", r#"{"file_path":"/repo/a.rs"}"#);
        assert_eq!(
            parse_record(&edit[..edit.len() - 3]),
            LineOutcome::Unreadable
        );
    }

    #[test]
    fn parse_line_and_parse_record_agree_on_calls() {
        let edit = record("Edit", r#"{"file_path":"/repo/a.rs"}"#);
        match parse_record(&edit) {
            LineOutcome::Calls(calls) => assert_eq!(calls, parse_line(&edit)),
            other => panic!("expected calls, got {other:?}"),
        }
        // A read-only tool is a readable record with nothing to record.
        let read = record("Read", r#"{"file_path":"/repo/a.rs"}"#);
        assert_eq!(parse_record(&read), LineOutcome::NoCalls);
    }
}

#[cfg(test)]
mod adv2_under_tests {
    use super::*;

    #[test]
    fn u01_the_fast_path_and_the_normaliser_agree_on_separator_shapes() {
        for (path, root, want) in [
            ("/w1/f", "/w1", true),
            ("/w1x/f", "/w1", false),
            ("/w1", "/w1/", true),
            ("/w1/", "/w1", true),
            ("//w1/f", "/w1", true),
            ("/w1//f", "/w1", true),
            ("/w1/./f", "/w1", true),
            ("/w1/.", "/w1", true),
            ("/w1/f/..", "/w1", true),
            ("/w1/..f", "/w1", true),
            ("/w1/.hidden", "/w1", true),
            ("/w1/...", "/w1", true),
            ("/w1x", "/w1/", false),
            ("/", "/", true),
            ("/a", "/", true),
            ("/a", "/w1/..", true),
            ("/w1/f", "/w1/f/", true),
            ("/w1/f/", "/w1/f", true),
        ] {
            assert_eq!(under(path, root), want, "under({path:?}, {root:?})");
        }
    }

    /// A relative root that normalises to nothing (`.`, `./`, `a/..`) becomes
    /// the empty string and then "owns" every absolute path.
    #[test]
    fn u02_a_relative_root_that_normalises_to_empty_owns_nothing() {
        for root in [".", "./", "a/..", "./."] {
            assert!(
                !under("/etc/passwd", root),
                "under(\"/etc/passwd\", {root:?}) claims an absolute path for a relative root"
            );
        }
    }

    /// The card's criterion replaces the earlier pin ("a backslash path is never
    /// under, by the byte rule"): a transcript written on Windows names its
    /// files `C:\repo\src\a.rs`, and a rule that can never match one drops
    /// every edit made there. A path with no drive letter or UNC prefix keeps
    /// the byte rule (`u03b`).
    #[test]
    fn u03_windows_paths_are_under_their_root_by_whole_components() {
        for (path, root, want) in [
            ("C:\\repo\\src\\a.rs", "C:\\repo", true),
            ("C:\\repo-other\\x", "C:\\repo", false),
            ("C:\\repo", "C:\\repo\\", true),
            ("C:\\repo\\..\\other\\x", "C:\\repo", false),
            ("C:\\repo\\a\\..\\b", "C:\\repo", true),
            ("c:/Repo/a.rs", "C:\\repo", true),
            ("D:\\repo\\a.rs", "C:\\repo", false),
            ("C:\\x", "C:\\", true),
            ("\\\\srv\\share\\dir\\f", "\\\\srv\\share", true),
            ("\\\\srv\\share2\\f", "\\\\srv\\share", false),
            ("C:\\repo\\a.rs", "/repo", false),
            ("/repo/a.rs", "C:\\repo", false),
        ] {
            assert_eq!(under(path, root), want, "under({path:?}, {root:?})");
        }
    }

    #[test]
    fn u03b_a_backslash_in_a_posix_name_is_not_a_separator() {
        assert!(!under("/a\\b/f", "/a"));
        assert!(under("/a\\b/f", "/a\\b"));
    }

    /// Whether `path` is under `root` as a pass decides it: the root prepared
    /// once (its real spelling, its volume's case handling), the path by text.
    fn owned(path: &str, root: &str) -> bool {
        deepest_root(path, &RootSet::new(&[root])).is_some()
    }

    /// `/var/...` and `/private/var/...` are one directory on macOS; a root
    /// reached through a link owns what is written under its target.
    #[test]
    fn u04_a_path_under_the_real_directory_is_under_a_root_spelled_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap();
        let spelled = tmp.path().to_str().unwrap();
        let file = real.join("sub").join("a.rs");
        assert!(owned(file.to_str().unwrap(), spelled), "{file:?} {spelled}");
        assert!(!owned(real.parent().unwrap().to_str().unwrap(), spelled));
    }

    #[cfg(unix)]
    #[test]
    fn u04b_a_symlinked_root_owns_its_target_and_not_the_other_way_round() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = tmp.path().canonicalize().unwrap().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let file = real.join("gone.rs");
        assert!(owned(file.to_str().unwrap(), link.to_str().unwrap()));
        // Written through the link, the path is taken as written: it is under
        // the link root, and not under the target root. The transcript's path
        // is not resolved (one filesystem question per call), so a directory
        // link inside the path is not followed.
        let through = link.join("gone.rs");
        assert!(owned(through.to_str().unwrap(), link.to_str().unwrap()));
        assert!(!owned(through.to_str().unwrap(), real.to_str().unwrap()));
        let sibling = real.parent().unwrap().join("real-other").join("x");
        assert!(!owned(sibling.to_str().unwrap(), link.to_str().unwrap()));
    }

    /// Case is ignored exactly where the root's volume ignores it, found by
    /// asking the volume, so the same test holds on a case-sensitive one.
    #[test]
    fn u05_case_is_ignored_only_where_the_volume_ignores_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("MixedCase");
        std::fs::create_dir_all(&root).unwrap();
        let flipped = root.parent().unwrap().join("mIXEDcASE");
        let ignores = flipped.exists();
        let file = flipped.join("a.rs");
        assert_eq!(
            owned(file.to_str().unwrap(), root.to_str().unwrap()),
            ignores,
            "volume ignores case: {ignores}"
        );
        let other = root.parent().unwrap().join("MixedCase-other").join("a.rs");
        assert!(!owned(other.to_str().unwrap(), root.to_str().unwrap()));
    }
}

#[cfg(test)]
mod reader_tests {
    use super::*;

    /// An assistant record with one content block of the given kind, in
    /// response `msg`, whose usage is `out` output tokens. Synthetic.
    fn assistant(ts: &str, msg: &str, block: &str, out: u64) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"{ts}","version":"2.1.241","cwd":"/repo","gitBranch":"main","message":{{"id":"{msg}","content":[{block}],"usage":{{"input_tokens":3,"output_tokens":{out},"cache_read_input_tokens":100,"cache_creation_input_tokens":7,"service_tier":"standard"}}}}}}"#
        )
    }

    fn bash(id: &str) -> String {
        format!(
            r#"{{"type":"tool_use","id":"{id}","name":"Bash","input":{{"command":"cargo test"}}}}"#
        )
    }

    fn edit(id: &str) -> String {
        format!(
            r#"{{"type":"tool_use","id":"{id}","name":"Edit","input":{{"file_path":"/repo/a.rs"}}}}"#
        )
    }

    fn thinking() -> String {
        r#"{"type":"thinking","thinking":"SYNTHETIC-REASONING"}"#.to_string()
    }

    /// A user record holding one tool result.
    fn result(ts: &str, id: &str, is_error: Option<bool>) -> String {
        let flag = is_error.map_or(String::new(), |e| format!(r#","is_error":{e}"#));
        format!(
            r#"{{"type":"user","sessionId":"S1","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{id}","content":"SYNTHETIC-OUTPUT"{flag}}}]}}}}"#
        )
    }

    fn feed(reader: &mut Reader, offset: u64, line: &str) -> Vec<ToolCall> {
        reader.locate(offset, offset ^ 0xabc);
        match reader.read(line) {
            LineOutcome::Calls(calls) => calls,
            LineOutcome::NoCalls => Vec::new(),
            LineOutcome::Unreadable => panic!("unreadable: {line}"),
        }
    }

    const T0: &str = "2026-09-01T12:00:00.000Z";
    const T0_2S: &str = "2026-09-01T12:00:02.500Z";

    #[test]
    fn a_call_is_written_with_the_error_flag_and_duration_of_its_result() {
        let mut reader = Reader::new(None);
        assert!(feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5)).is_empty());
        assert_eq!(reader.held_from(), Some(0), "the call is owed its result");
        let done = feed(&mut reader, 400, &result(T0_2S, "tu1", Some(true)));
        assert_eq!(done.len(), 2, "the call, and the failure of its result");
        assert_eq!(done[1].action(), TOOL_ERROR);
        let call = &done[0];
        assert_eq!(call.tool, "Bash");
        assert_eq!(call.result, CallResult::Errored);
        assert_eq!(call.duration_ms, Some(2500));
        // The row is the call line's, not the result line's.
        let origin = call.origin.expect("origin");
        assert_eq!((origin.offset, origin.ordinal), (0, 0));
        assert_eq!(origin.digest, 0xabc);
    }

    /// A result record with a structured `toolUseResult`, as Claude Code writes
    /// it (`toolUseResult` is a sibling of `message`, and a string in some
    /// records).
    fn result_with(ts: &str, id: &str, tool_use_result: &str) -> String {
        format!(
            r#"{{"type":"user","sessionId":"S1","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{id}","content":"SYNTHETIC-OUTPUT","is_error":false}}]}},"toolUseResult":{tool_use_result}}}"#
        )
    }

    #[test]
    fn a_call_moved_to_the_background_is_marked_whichever_side_says_so() {
        // The result names a background task (a call that outlived its timeout,
        // or one the agent backgrounded); no other shape of `toolUseResult`
        // does, and none of them makes the record unreadable.
        for (tool_use_result, background) in [
            (
                r#"{"stdout":"","stderr":"","backgroundTaskId":"b1","timedOutAfterMs":600000}"#,
                true,
            ),
            (r#"{"stdout":"x","stderr":"","interrupted":false}"#, false),
            (r#""Error: exit 1""#, false),
            (r#"[1,2]"#, false),
            ("null", false),
            ("7", false),
            ("true", false),
            ("{}", false),
        ] {
            let mut reader = Reader::new(None);
            assert!(feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5)).is_empty());
            let done = feed(
                &mut reader,
                400,
                &result_with(T0_2S, "tu1", tool_use_result),
            );
            assert_eq!(done.len(), 1, "{tool_use_result}");
            assert_eq!(done[0].result, CallResult::Succeeded, "{tool_use_result}");
            assert_eq!(done[0].background, background, "{tool_use_result}");
        }
        // The input's own flag, however it is spelled, and only a plain false
        // is a call that ran in the foreground.
        for (flag, background) in [
            (r#","run_in_background":true"#, true),
            (r#","run_in_background":"true""#, true),
            (r#","run_in_background":1"#, true),
            (r#","run_in_background":false"#, false),
            (r#","run_in_background":null"#, false),
            ("", false),
        ] {
            let block = format!(
                r#"{{"type":"tool_use","id":"tu1","name":"Bash","input":{{"command":"git commit -m x"{flag}}}}}"#
            );
            let mut reader = Reader::new(None);
            assert!(feed(&mut reader, 0, &assistant(T0, "m1", &block, 5)).is_empty());
            let done = feed(&mut reader, 400, &result(T0_2S, "tu1", Some(false)));
            assert_eq!(done[0].background, background, "{flag}");
        }
    }

    /// A result record with the given `content` (any JSON) and no
    /// `toolUseResult`, as a subagent's transcript writes it.
    fn result_text(ts: &str, id: &str, content: &str) -> String {
        format!(
            r#"{{"type":"user","sessionId":"S1","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{id}","content":{content},"is_error":false}}]}}}}"#
        )
    }

    #[test]
    fn a_result_that_says_the_call_was_handed_off_is_marked_in_any_case_and_shape() {
        for (content, background) in [
            // The three wordings read off real transcripts (2.1.237 - 2.1.317).
            (
                r#""Command did not complete within its 120s timeout and was moved to the background (ID: bx). Output is being written to: /tmp/bx.output""#,
                true,
            ),
            (
                r#""Command was moved to the background (ID: b1) after running for 180s. Output is being written to: /tmp/b1.output""#,
                true,
            ),
            (
                r#""Command running in background with ID: b2. Output is being written to: /tmp/b2.output""#,
                true,
            ),
            // Partial output first, a list of blocks, another case.
            (
                r#""/dev/disk3s1s1  926Gi  % /\nCommand did not complete within its 120s timeout and was moved to the background""#,
                true,
            ),
            (
                r#"[{"type":"text","text":"COMMAND DID NOT COMPLETE WITHIN its 30s timeout"}]"#,
                true,
            ),
            (
                r#"[{"type":"text","text":"x"},{"type":"text","text":"Moved To The Background"}]"#,
                true,
            ),
            (r#""Exit code 124\nCommand timed out after 2m 0s""#, true),
            // Outputs that say nothing of the kind, whatever their shape.
            (r#""[main abc] fix: parser""#, false),
            (r#""""#, false),
            (r#"[]"#, false),
            (
                r#"[{"type":"image","source":{"data":"background"}}]"#,
                false,
            ),
            ("null", false),
            ("7", false),
            ("true", false),
            (r#"{"unexpected":"moved to the background"}"#, false),
        ] {
            let mut reader = Reader::new(None);
            assert!(feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5)).is_empty());
            let done = feed(&mut reader, 400, &result_text(T0_2S, "tu1", content));
            assert_eq!(done.len(), 1, "{content}");
            assert_eq!(done[0].result, CallResult::Succeeded, "{content}");
            assert_eq!(done[0].background, background, "{content}");
        }
    }

    #[test]
    fn a_result_as_late_as_the_timeout_with_no_structured_result_is_marked() {
        const T_120S: &str = "2026-09-01T12:02:00.356Z";
        const T_119S: &str = "2026-09-01T12:01:59.100Z";
        const T_118S: &str = "2026-09-01T12:01:58.500Z";
        const T_300S: &str = "2026-09-01T12:04:59.500Z";
        let timeout =
            |ms: Option<u64>| ms.map_or(String::new(), |ms| format!(r#","timeout":{ms}"#));
        for (timeout_input, done_at, structured, background) in [
            // The default 120 s timeout, to a second short of it.
            (None, T_120S, false, true),
            (None, T_119S, false, true),
            (None, T_118S, false, false),
            // The call's own timeout.
            (Some(300_000), T_300S, false, true),
            (Some(300_000), T_120S, false, false),
            (Some(600_000), T_300S, false, false),
            // A `toolUseResult` says the call finished, however late.
            (None, T_120S, true, false),
        ] {
            let block = format!(
                r#"{{"type":"tool_use","id":"tu1","name":"Bash","input":{{"command":"git commit -m x"{}}}}}"#,
                timeout(timeout_input)
            );
            let line = if structured {
                result_with(
                    done_at,
                    "tu1",
                    r#"{"stdout":"ok","stderr":"","interrupted":false}"#,
                )
            } else {
                result_text(done_at, "tu1", r#""ok""#)
            };
            let mut reader = Reader::new(None);
            assert!(feed(&mut reader, 0, &assistant(T0, "m1", &block, 5)).is_empty());
            let done = feed(&mut reader, 400, &line);
            assert_eq!(
                done[0].background, background,
                "timeout {timeout_input:?} done {done_at} structured {structured}"
            );
        }
    }

    /// An assistant record holding one Bash call, for message `message_id`, as
    /// the block `block` of its API response.
    fn bash_in(message_id: &str, id: &str, ts: &str, block: u64) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"{ts}","version":"2.1.255","apiBlockIndex":{block},"cwd":"/repo","gitBranch":"main","message":{{"id":"{message_id}","content":[{{"type":"tool_use","id":"{id}","name":"Bash","input":{{"command":"git commit -m x"}}}}]}}}}"#
        )
    }

    /// An assistant record holding only thinking, block `block` of `message_id`.
    fn thinking_in(message_id: &str, ts: &str, block: u64) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"{ts}","version":"2.1.255","apiBlockIndex":{block},"cwd":"/repo","message":{{"id":"{message_id}","content":[{{"type":"thinking","thinking":"SYNTHETIC-REASONING"}}]}}}}"#
        )
    }

    /// The `cwd_trusted` of the call `id`, once its result is read.
    fn trusted_after(reader: &mut Reader, offset: u64, id: &str) -> bool {
        feed(reader, offset, &result(T0_2S, id, Some(false)))[0].cwd_trusted
    }

    #[test]
    fn only_the_first_bash_call_of_a_message_has_a_known_cwd() {
        let mut reader = Reader::new(None);
        // One message, one record per call, as Claude Code writes it.
        feed(&mut reader, 0, &bash_in("m1", "a", T0, 0));
        feed(&mut reader, 100, &bash_in("m1", "b", T0, 1));
        feed(&mut reader, 200, &bash_in("m2", "c", T0, 0));
        feed(&mut reader, 300, &bash_in("m1", "d", T0, 2));
        // A message with no id has no first call to know.
        feed(&mut reader, 400, &bash_in("", "e", T0, 0));
        let mut trusted = Vec::new();
        for (offset, id) in [(500, "a"), (600, "b"), (700, "c"), (800, "d"), (900, "e")] {
            let done = feed(&mut reader, offset, &result(T0_2S, id, Some(false)));
            trusted.push((id, done[0].cwd_trusted));
        }
        assert_eq!(
            trusted,
            [
                ("a", true),
                ("b", false),
                ("c", true),
                ("d", false),
                ("e", false)
            ]
        );
    }

    /// A resumed session's copy can hold a later call of a message without the
    /// earlier one that did a `cd` (a real pair of files: the original holds
    /// blocks 0 thinking, 1 Bash, 2 Bash, the copy 0 thinking and 2 Bash, its
    /// parent links rewritten so the chain still looks whole). The block
    /// numbers are what shows the gap.
    #[test]
    fn a_call_is_trusted_only_when_the_file_holds_every_earlier_block_of_its_message() {
        // The whole message: thinking, then two calls.
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &thinking_in("m1", T0, 0));
        feed(&mut reader, 100, &bash_in("m1", "a", T0, 1));
        feed(&mut reader, 200, &bash_in("m1", "b", T0, 2));
        assert!(trusted_after(&mut reader, 300, "a"));
        assert!(!trusted_after(&mut reader, 400, "b"));

        // The copy: block 1 (the first call) is not in the file.
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &thinking_in("m1", T0, 0));
        feed(&mut reader, 100, &bash_in("m1", "b", T0, 2));
        assert!(!trusted_after(&mut reader, 200, "b"), "block 1 is missing");

        // The copy holding the call alone, and a call whose own block is the
        // first of its message.
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &bash_in("m1", "b", T0, 2));
        feed(&mut reader, 100, &bash_in("m2", "c", T0, 0));
        assert!(!trusted_after(&mut reader, 200, "b"));
        assert!(trusted_after(&mut reader, 300, "c"));

        // A record with no block index (older Claude Code), or an impossible
        // one, cannot show that nothing is missing.
        let mut reader = Reader::new(None);
        let bare = bash_in("m1", "a", T0, 0).replace(r#""apiBlockIndex":0,"#, "");
        feed(&mut reader, 0, &bare);
        feed(&mut reader, 100, &bash_in("m2", "b", T0, 64));
        assert!(!trusted_after(&mut reader, 200, "a"));
        assert!(!trusted_after(&mut reader, 300, "b"));
    }

    #[test]
    fn two_bash_blocks_of_one_record_and_a_file_tool_in_between() {
        let mut reader = Reader::new(None);
        let line = format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"{T0}","apiBlockIndex":0,"cwd":"/repo","message":{{"id":"m1","content":[{},{},{}]}}}}"#,
            edit("e1"),
            bash("b1"),
            bash("b2"),
        );
        feed(&mut reader, 0, &line);
        let mut done = Vec::new();
        for (offset, id) in [(100, "b1"), (200, "b2")] {
            done.extend(feed(&mut reader, offset, &result(T0_2S, id, Some(false))));
        }
        assert_eq!(
            done.iter()
                .map(|c| (c.tool.as_str(), c.cwd_trusted))
                .collect::<Vec<_>>(),
            [("Bash", true), ("Bash", false)]
        );
    }

    #[test]
    fn a_result_without_the_error_flag_is_a_success_not_an_unknown() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &edit("tu1"), 5));
        let done = feed(&mut reader, 10, &result(T0_2S, "tu1", None));
        assert_eq!(done[0].result, CallResult::Succeeded);
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &edit("tu2"), 5));
        let done = feed(&mut reader, 10, &result(T0_2S, "tu2", Some(false)));
        assert_eq!(done[0].result, CallResult::Succeeded);
    }

    #[test]
    fn a_result_older_than_its_call_has_no_duration_rather_than_a_negative_one() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0_2S, "m1", &bash("tu1"), 5));
        let done = feed(&mut reader, 10, &result(T0, "tu1", None));
        assert_eq!(done[0].duration_ms, None);
    }

    #[test]
    fn a_call_with_no_result_stays_held_and_is_then_written_unobserved() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        // The file is live: nothing is given up on.
        assert!(reader.finish(false).is_empty());
        assert_eq!(reader.held_from(), Some(0));
        // Still: it is written as it stands, and says it has no result.
        let flushed = reader.finish(true);
        assert_eq!(flushed.iter().filter(|c| c.tool == "Bash").count(), 1);
        let call = flushed.iter().find(|c| c.tool == "Bash").unwrap();
        assert_eq!(call.result, CallResult::Unobserved);
        assert_eq!(call.duration_ms, None);
        assert_eq!(reader.held_from(), None);
    }

    #[test]
    fn the_cursor_is_held_at_the_earliest_line_still_owed() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 100, &assistant(T0, "m1", &bash("a"), 5));
        feed(&mut reader, 300, &assistant(T0, "m2", &bash("b"), 5));
        assert_eq!(reader.held_from(), Some(100));
        feed(&mut reader, 500, &result(T0_2S, "a", None));
        assert_eq!(reader.held_from(), Some(300));
    }

    #[test]
    fn a_call_in_the_middle_of_a_response_holds_the_cursor_at_the_responses_start() {
        // m1 is written over two records and its second holds a call with no
        // result; m2 has started, so m1's tokens have been written, identified by
        // the first record of m1. Held at the call, the next pass would meet m1
        // half-way and identify its tokens by the call's line: a second row.
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &thinking(), 42));
        feed(&mut reader, 100, &assistant(T0, "m1", &bash("a"), 42));
        let closed: Vec<ToolCall> = feed(&mut reader, 300, &assistant(T0_2S, "m2", &thinking(), 1))
            .into_iter()
            .filter(|c| c.tool == USAGE_TOOL)
            .collect();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].origin.map(|o| o.offset), Some(0));
        assert_eq!(
            reader.held_from(),
            Some(0),
            "the owed call lies inside m1, whose tokens are identified by its first record"
        );
        // Read again from there, as the pass does: the same identity.
        let mut again = Reader::new(None);
        feed(&mut again, 0, &assistant(T0, "m1", &thinking(), 42));
        feed(&mut again, 100, &assistant(T0, "m1", &bash("a"), 42));
        let redone: Vec<ToolCall> = feed(&mut again, 300, &assistant(T0_2S, "m2", &thinking(), 1))
            .into_iter()
            .filter(|c| c.tool == USAGE_TOOL)
            .collect();
        assert_eq!(
            redone.iter().map(|c| c.origin).collect::<Vec<_>>(),
            closed.iter().map(|c| c.origin).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_call_far_behind_the_newest_record_is_given_up_on() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        // Twenty minutes later by the transcript's own clock: past any command's limit.
        let late = "2026-09-01T12:20:00.000Z";
        let out = feed(&mut reader, 900, &assistant(late, "m2", &thinking(), 9));
        let call = out.iter().find(|c| c.tool == "Bash").expect("given up on");
        assert_eq!(call.result, CallResult::Unobserved);
        // A call 14 minutes behind is not.
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        let soon = "2026-09-01T12:14:00.000Z";
        assert!(
            feed(&mut reader, 900, &assistant(soon, "m2", &thinking(), 9))
                .iter()
                .all(|c| c.tool != "Bash")
        );
    }

    #[test]
    fn the_calls_waiting_for_results_are_bounded() {
        let mut reader = Reader::new(None);
        let mut written = 0;
        for i in 0..(MAX_PENDING as u64 + 10) {
            let id = format!("tu{i}");
            written += feed(
                &mut reader,
                i * 10,
                &assistant(T0, &format!("m{i}"), &bash(&id), 1),
            )
            .iter()
            .filter(|c| c.tool == "Bash")
            .count();
        }
        assert_eq!(written, 10, "the oldest ten were pushed out unpaired");
        assert!(reader.pending.len() <= MAX_PENDING);
    }

    #[test]
    fn a_response_is_counted_once_however_many_records_repeat_its_usage() {
        // One response, three records (thinking, then two tool calls), each
        // repeating the response's usage; counting per record would triple it.
        let mut reader = Reader::new(None);
        let mut usage = Vec::new();
        for (offset, block) in [(0, thinking()), (100, bash("a")), (200, edit("b"))] {
            usage.extend(
                feed(&mut reader, offset, &assistant(T0, "m1", &block, 42))
                    .into_iter()
                    .filter(|c| c.tool == USAGE_TOOL),
            );
        }
        assert!(usage.is_empty(), "the response is still being read");
        assert_eq!(reader.held_from(), Some(0));
        // The next response closes it.
        let closed: Vec<ToolCall> = feed(&mut reader, 300, &assistant(T0_2S, "m2", &thinking(), 1))
            .into_iter()
            .filter(|c| c.tool == USAGE_TOOL)
            .collect();
        assert_eq!(closed.len(), 1);
        let counted = closed[0].usage.expect("usage");
        assert_eq!(
            counted,
            TokenUsage {
                input: 3,
                output: 42,
                cache_read: 100,
                cache_creation: 7,
                ..TokenUsage::default()
            }
        );
        assert_eq!(closed[0].message_id.as_deref(), Some("m1"));
        assert_eq!(closed[0].action(), "session.usage");
        // Its identity is the first record of the response.
        assert_eq!(closed[0].origin.map(|o| o.offset), Some(0));
        // Never counted again, even if its records come round once more (here
        // m2, which was open, is closed by the interruption and counted once).
        let again = feed(&mut reader, 400, &assistant(T0_2S, "m1", &thinking(), 42));
        assert!(again.iter().all(|c| c.message_id.as_deref() != Some("m1")));
        let rest = reader.finish(true);
        assert!(rest.iter().all(|c| c.message_id.as_deref() != Some("m1")));
    }

    #[test]
    fn the_last_response_is_written_when_the_file_has_gone_still() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &thinking(), 42));
        assert!(reader.finish(false).is_empty());
        assert_eq!(reader.held_from(), Some(0));
        let last = reader.finish(true);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].usage.map(|u| u.output), Some(42));
    }

    #[test]
    fn a_record_without_counts_is_not_a_response_that_used_none() {
        let mut reader = Reader::new(None);
        let bare = r#"{"type":"assistant","sessionId":"S1","timestamp":"2026-09-01T12:00:00.000Z","cwd":"/repo","message":{"id":"m1","content":[]}}"#;
        feed(&mut reader, 0, bare);
        assert_eq!(reader.held_from(), None);
        assert!(reader.finish(true).is_empty());
    }

    #[test]
    fn a_subagent_transcript_names_its_agent_on_every_row() {
        assert_eq!(
            subagent_id_of(std::path::Path::new("/p/s/subagents/agent-a1b2c3.jsonl")).as_deref(),
            Some("a1b2c3")
        );
        assert_eq!(subagent_id_of(std::path::Path::new("/p/s.jsonl")), None);
        assert_eq!(
            subagent_id_of(std::path::Path::new("/p/agent-.jsonl")),
            None
        );
        let mut reader = Reader::for_path(std::path::Path::new("/p/agent-a1b2c3.jsonl"));
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        let mut rows = feed(&mut reader, 10, &result(T0_2S, "tu1", None));
        rows.extend(reader.finish(true));
        assert_eq!(rows.len(), 2, "the call and its response's usage");
        assert!(rows
            .iter()
            .all(|r| r.subagent_id.as_deref() == Some("a1b2c3")));
        // The session id is still the parent's: that is why the id is needed.
        assert!(rows.iter().all(|r| r.session_id == "S1"));
        let mut own = Reader::for_path(std::path::Path::new("/p/S1.jsonl"));
        feed(&mut own, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        let own_rows = feed(&mut own, 10, &result(T0_2S, "tu1", None));
        assert_eq!(own_rows[0].subagent_id, None);
    }

    #[test]
    fn a_result_and_a_prompt_are_read_once_and_a_line_that_shows_nothing_never() {
        let parses = |reader: &mut Reader, line: &str| {
            let before = PARSES.with(std::cell::Cell::get);
            let outcome = reader.read(line);
            (outcome, PARSES.with(std::cell::Cell::get) - before)
        };
        let mut reader = Reader::new(None);
        let prompt = r#"{"type":"user","uuid":"u1","sessionId":"S1","timestamp":"2026-09-01T12:00:00.000Z","message":{"role":"user","content":"SYNTHETIC-PROMPT"}}"#;
        let (outcome, count) = parses(&mut reader, prompt);
        assert_eq!(count, 1);
        assert!(matches!(&outcome, LineOutcome::Calls(calls) if calls.len() == 1));
        assert!(!format!("{outcome:?}").contains("SYNTHETIC-PROMPT"));
        assert_eq!(parses(&mut reader, &result(T0_2S, "tuX", None)).1, 1);
        // Most of the other lines are never built into a document.
        for line in [
            r#"{"type":"attachment","uuid":"u2","attachment":{"type":"skill_listing","content":"x"}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"\"type\":\"user\""}"#,
            r#"{"type":"last-prompt","lastPrompt":"SYNTHETIC-PROMPT"}"#,
        ] {
            assert_eq!(parses(&mut reader, line), (LineOutcome::NoCalls, 0));
        }
    }

    #[test]
    fn a_result_for_a_call_that_was_never_held_writes_only_its_failure() {
        // The call was in an earlier pass's range and is owed to that pass.
        let mut reader = Reader::new(None);
        let done = feed(&mut reader, 0, &result(T0_2S, "gone", Some(true)));
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].action(), TOOL_ERROR);
        assert_eq!(done[0].object(), "gone");
        assert_eq!(
            done[0].tool, "",
            "its tool was not seen, and is not guessed"
        );
        assert!(feed(&mut reader, 9, &result(T0_2S, "gone", None)).is_empty());
    }

    #[test]
    fn the_tool_names_remembered_are_bounded() {
        let mut reader = Reader::new(None);
        for n in 0..=MAX_TOOL_NAMES {
            let read = format!(r#"{{"type":"tool_use","id":"r{n}","name":"Read","input":{{}}}}"#);
            feed(&mut reader, n as u64, &assistant(T0, "m1", &read, 5));
        }
        assert_eq!(reader.tool_names.len(), MAX_TOOL_NAMES);
        let tool = |reader: &mut Reader, id: &str| {
            feed(reader, 9_999, &result(T0_2S, id, Some(true)))[0]
                .tool
                .clone()
        };
        assert_eq!(tool(&mut reader, "r1"), "Read");
        assert_eq!(tool(&mut reader, "r0"), "", "the oldest was forgotten");
        assert_eq!(reader.held_from(), Some(0), "only the response is held");
    }

    #[test]
    fn a_head_field_of_another_type_does_not_cost_the_call_its_result() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        let odd = result(T0_2S, "tu1", Some(true)).replace(
            r#""sessionId":"S1""#,
            r#""sessionId":4,"promptId":{"a":1},"cwd":[]"#,
        );
        let done = feed(&mut reader, 400, &odd);
        assert_eq!(done.len(), 1, "a failure with no session has no place");
        assert_eq!(done[0].result, CallResult::Errored);
        assert_eq!(done[0].prompt_id, None);
    }

    /// What Claude Code writes when a request to the model failed for good.
    fn api_error(rest: &str) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"S1","timestamp":"{T0}","cwd":"/repo",{rest},"message":{{"id":"m9","model":"<synthetic>","content":[{{"type":"text","text":"SYNTHETIC-MESSAGE"}}],"usage":{{"input_tokens":0,"output_tokens":0}}}}}}"#
        )
    }

    #[test]
    fn a_turn_that_ended_on_a_failed_request_is_one_row_without_its_message() {
        let mut reader = Reader::new(Some("a7".into()));
        let limit =
            r#""uuid":"u9","isApiErrorMessage":true,"error":"rate_limit","apiErrorStatus":429"#;
        let rows = feed(&mut reader, 40, &api_error(limit));
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!((row.action(), row.object()), (TURN_ERROR, "u9".to_string()));
        assert!(ACTIONS.contains(&row.action()));
        assert_eq!(row.subagent_id.as_deref(), Some("a7"));
        let class = context::ErrorClass::RateLimited;
        let line_id = "u9".to_string();
        assert_eq!(row.trace, Some(TraceRow::TurnFailed { line_id, class }));
        assert_eq!(row.origin.map(|o| o.offset), Some(40));
        assert!(!format!("{row:?}").contains("SYNTHETIC-MESSAGE"));
    }

    #[test]
    fn an_ordinary_response_and_a_line_without_an_id_are_no_failed_turn() {
        for rest in [
            r#""uuid":"u9","isApiErrorMessage":false"#,
            r#""isApiErrorMessage":true,"error":"rate_limit""#,
        ] {
            let mut reader = Reader::new(None);
            assert!(feed(&mut reader, 0, &api_error(rest)).is_empty(), "{rest}");
        }
        // An error in another shape costs neither the failure nor the counts.
        let odd =
            r#""uuid":"u9","isApiErrorMessage":true,"error":{"type":"x"},"apiErrorStatus":504"#;
        let mut reader = Reader::new(None);
        let mut rows = feed(&mut reader, 0, &api_error(odd));
        rows.extend(reader.finish(true));
        let actions: Vec<&str> = rows.iter().map(ToolCall::action).collect();
        assert_eq!(actions, [TURN_ERROR, USAGE]);
        assert!(matches!(
            &rows[0].trace,
            Some(TraceRow::TurnFailed { class, .. }) if *class == context::ErrorClass::Timeout
        ));
    }

    #[test]
    fn what_a_result_said_is_never_carried() {
        let mut reader = Reader::new(None);
        feed(&mut reader, 0, &assistant(T0, "m1", &bash("tu1"), 5));
        let done = feed(&mut reader, 10, &result(T0_2S, "tu1", Some(true)));
        let shown = format!("{done:?}");
        assert!(!shown.contains("SYNTHETIC-OUTPUT"));
        assert!(!shown.contains("SYNTHETIC-REASONING"));
    }

    #[test]
    fn a_usage_row_carries_the_model_the_one_hour_cache_writes_and_the_searches() {
        // Once per path: a record with no call, and a record that holds one.
        for block in [thinking(), bash("a")] {
            let line = format!(
                r#"{{"type":"assistant","sessionId":"S1","timestamp":"{T0}","cwd":"/repo","message":{{"id":"m1","model":"claude-opus-5-5","content":[{block}],"usage":{{"input_tokens":8,"output_tokens":706,"cache_read_input_tokens":134014,"cache_creation_input_tokens":24259,"cache_creation":{{"ephemeral_1h_input_tokens":24000,"ephemeral_5m_input_tokens":259}},"server_tool_use":{{"web_search_requests":2,"web_fetch_requests":0}}}}}}}}"#
            );
            let mut reader = Reader::new(None);
            let mut rows = feed(&mut reader, 0, &line);
            rows.extend(reader.finish(true));
            let usage: Vec<_> = rows.iter().filter(|c| c.tool == USAGE_TOOL).collect();
            assert_eq!(usage.len(), 1, "{line}");
            assert_eq!(usage[0].model.as_deref(), Some("claude-opus-5-5"));
            assert_eq!(
                usage[0].usage,
                Some(TokenUsage {
                    input: 8,
                    output: 706,
                    cache_read: 134_014,
                    cache_creation: 24_259,
                    cache_creation_1h: 24_000,
                    web_search_requests: 2,
                })
            );
        }
    }
}
