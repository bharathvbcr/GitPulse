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
//!   mid-file (the cursor resumed) takes them by replaying the file's context
//!   lines from its start, under a byte budget (`CodexParser::recover`).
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
//! extracted; prompts, reasoning and prose are never kept.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{CallResult, LineOrigin, ToolCall, PENDING_MAX_AGE_MS};

mod js;

/// Maximum number of pending Codex tool calls held while waiting for output.
const MAX_PENDING: usize = 256;

/// The variable that moves the Codex rollout directory, as
/// `GITPULSE_TRANSCRIPT_ROOT` moves Claude's. It wins over `CODEX_HOME`.
pub(crate) const ROOT_ENV: &str = "GITPULSE_CODEX_TRANSCRIPT_ROOT";

/// The most of one rollout replayed from its start, on a resume, to recover what
/// its `session_meta` and `turn_context` lines said. A rollout resumed past it
/// has its calls counted unread rather than placed by a directory that may be
/// stale; below it, the replay is paid for from the pass's budget
/// ([`super::source::RESUME_PASS_BYTES`]) and deferred, never dropped, when that runs out.
const RESUME_FILE_BYTES: u64 = 128 << 20;

/// The longest single line read on a resume (the `session_meta` line carries the
/// whole system prompt).
const RESUME_LINE_BYTES: u64 = 8 << 20;

pub(super) struct CodexSource;

impl TranscriptSource for CodexSource {
    fn name(&self) -> &'static str {
        "Codex"
    }

    fn actor_id(&self) -> &'static str {
        "codex"
    }

    fn roots(&self) -> SourceRoots {
        if let Some(path) = std::env::var_os(ROOT_ENV).filter(|p| !p.is_empty()) {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        // Codex's own home: `CODEX_HOME`, else `~/.codex`; an empty value is
        // unset (`codex-rs/utils/home-dir/src/lib.rs`). Its sessions are below it.
        let home = std::env::var_os("CODEX_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| super::dirs_home().map(|home| home.join(".codex")));
        SourceRoots::one(home.map(|home| SourceRoot {
            path: home.join("sessions"),
            explicit: false,
        }))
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

    fn open(&self, path: &Path, start: u64, budget: &mut u64) -> Option<Box<dyn RecordParser>> {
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

/// A Codex tool call held while waiting for its matching `function_call_output`
/// or `custom_tool_call_output` line.
struct HeldCodexCall {
    call: ToolCall,
    origin_offset: u64,
}

/// What a rollout's earlier lines said about the ones after them, plus any
/// in-flight tool calls waiting for their matching output records.
#[derive(Default)]
struct CodexParser {
    thread: String,
    cwd: String,
    version: String,
    /// A resume could not recover the context it needs (the rollout's start was
    /// not read in full), so no call after it can be placed.
    lost: bool,
    line: Option<(u64, u64)>,
    pending: VecDeque<HeldCodexCall>,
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

/// Payload `type`s of a `response_item` that can close a pending tool call.
const OUTPUT_NEEDLES: [&str; 2] = ["\"function_call_output\"", "\"custom_tool_call_output\""];

impl RecordParser for CodexParser {
    fn parse(&mut self, line: &str) -> Parsed {
        let Ok(head) = serde_json::from_str::<Head<'_>>(line) else {
            return Parsed::skipped();
        };
        let (Some(kind), Some(_)) = (head.kind.as_deref(), head.payload.as_ref()) else {
            return Parsed::skipped();
        };
        if let Some(ts) = head.timestamp.as_deref() {
            self.note_time(ts);
        }
        match kind {
            "session_meta" | "turn_context" => {
                if let Some(record) = parse_value(line) {
                    self.note_context(kind, &record["payload"]);
                    return Parsed {
                        calls: self.expire(),
                        skipped: 0,
                    };
                }
                Parsed::skipped()
            }
            "response_item" => {
                let has_call = CALL_NEEDLES.iter().any(|needle| line.contains(needle));
                let has_output = !self.pending.is_empty()
                    && OUTPUT_NEEDLES.iter().any(|needle| line.contains(needle));
                if !has_call && !has_output {
                    return Parsed {
                        calls: self.expire(),
                        skipped: 0,
                    };
                }
                let Some(record) = parse_value(line) else {
                    return Parsed::skipped();
                };
                let payload = &record["payload"];
                match payload["type"].as_str() {
                    Some("function_call_output") | Some("custom_tool_call_output") => {
                        self.output_in(payload, head.timestamp.as_deref())
                    }
                    _ => self.calls_in(payload, head.timestamp.as_deref()),
                }
            }
            "token_usage_record" => {
                let Some(record) = parse_value(line) else {
                    return Parsed::skipped();
                };
                let mut parsed = self.usage_in(&record["payload"], head.timestamp.as_deref());
                parsed.calls.extend(self.expire());
                parsed
            }
            other if INERT.contains(&other) => Parsed {
                calls: self.expire(),
                skipped: 0,
            },
            _ => Parsed::skipped(),
        }
    }

    fn locate(&mut self, offset: u64, digest: u64) {
        self.line = Some((offset, digest));
    }

    fn held_from(&self) -> Option<u64> {
        self.pending.iter().map(|held| held.origin_offset).min()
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
}

fn parse_value(line: &str) -> Option<serde_json::Value> {
    serde_json::from_str(line).ok()
}

impl CodexParser {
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
                usage: Some(super::transcript::TokenUsage {
                    input: input.saturating_sub(cached),
                    output,
                    cache_read: cached,
                    cache_creation: count("cache_write_input_tokens").unwrap_or(0),
                }),
                ..ToolCall::default()
            }],
            skipped: 0,
        }
    }

    fn note_time(&mut self, ts: &str) {
        if let Some(at) = crate::ledger::ids::parse_event_time(ts) {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }
    }

    fn origin(&self, ordinal: usize) -> Option<LineOrigin> {
        self.line.map(|(offset, digest)| LineOrigin {
            offset,
            ordinal,
            digest,
        })
    }

    /// Flushes calls that have waited past [`MAX_PENDING`] or [`PENDING_MAX_AGE_MS`]
    /// as [`CallResult::Unobserved`], mirroring `transcript::Reader::expire`.
    fn expire(&mut self) -> Vec<ToolCall> {
        let mut out = Vec::new();
        while self.pending.len() > MAX_PENDING {
            out.extend(self.pending.pop_front().map(|held| held.call));
        }
        if let Some(newest) = self.newest_ms {
            let aged = |held: &HeldCodexCall| {
                crate::ledger::ids::parse_event_time(&held.call.ts_utc)
                    .is_some_and(|at| newest.saturating_sub(at) > PENDING_MAX_AGE_MS)
            };
            while self.pending.front().is_some_and(aged) {
                out.extend(self.pending.pop_front().map(|held| held.call));
            }
        }
        out
    }

    fn output_in(&mut self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let Some(call_id) = payload["call_id"].as_str().filter(|s| !s.is_empty()) else {
            return Parsed {
                calls: self.expire(),
                skipped: 0,
            };
        };
        let result = extract_output_result(payload);
        let at_ms = timestamp.and_then(crate::ledger::ids::parse_event_time);
        let mut out = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.pending.len());
        while let Some(mut held) = self.pending.pop_front() {
            if held.call.tool_use_id.as_deref() == Some(call_id) {
                held.call.result = result;
                held.call.duration_ms = at_ms
                    .zip(crate::ledger::ids::parse_event_time(&held.call.ts_utc))
                    .and_then(|(done, began)| {
                        done.checked_sub(began)
                            .and_then(|span| i64::try_from(span).ok())
                    });
                out.push(held.call);
            } else {
                remaining.push_back(held);
            }
        }
        self.pending = remaining;
        out.extend(self.expire());
        Parsed {
            calls: out,
            skipped: 0,
        }
    }

    fn calls_in(&mut self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let Some(found) = scan_payload(payload) else {
            return Parsed {
                calls: self.expire(),
                skipped: 0,
            };
        };
        if found.commands.is_empty() && found.patched.is_empty() && found.unread == 0 {
            return Parsed {
                calls: self.expire(),
                skipped: 0,
            };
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
            parsed.calls.extend(self.expire());
            return parsed;
        };
        let call_id = payload["call_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cwd_trusted = found.cwd_trusted && !self.lost && !self.cwd.is_empty();
        let make_call = |tool: &str,
                         cwd: &str,
                         file_path: Option<String>,
                         command: Option<String>,
                         trusted: bool| ToolCall {
            session_id: self.thread.clone(),
            ts_utc: ts_utc.to_string(),
            version: self.version.clone(),
            cwd: cwd.to_string(),
            git_branch: None,
            tool: tool.to_string(),
            file_path,
            command,
            tool_use_id: call_id.clone(),
            cwd_trusted: trusted,
            ..ToolCall::default()
        };
        let mut built = Vec::with_capacity(found.commands.len() + found.patched.len());
        for command in found.commands {
            // A relative workdir is relative to the turn's directory.
            let cwd = match command.workdir {
                Some(dir) if super::transcript::is_absolute_text(&dir) => dir,
                Some(dir) => format!("{}/{dir}", self.cwd.trim_end_matches('/')),
                None => self.cwd.clone(),
            };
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
            if let (Some(_), Some(origin)) = (&call.tool_use_id, call.origin) {
                self.pending.push_back(HeldCodexCall {
                    call,
                    origin_offset: origin.offset,
                });
            } else {
                parsed.calls.push(call);
            }
        }
        parsed.calls.extend(self.expire());
        parsed
    }
}

/// Maps a Codex `function_call_output` or `custom_tool_call_output` payload to
/// [`CallResult::Succeeded`] or [`CallResult::Errored`].
fn extract_output_result(payload: &serde_json::Value) -> CallResult {
    if let Some(res) = output_object_result(payload) {
        return res;
    }
    match &payload["output"] {
        serde_json::Value::Object(_) => {
            if let Some(res) = output_object_result(&payload["output"]) {
                return res;
            }
        }
        serde_json::Value::String(s) => {
            if let Some(res) = output_string_result(s) {
                return res;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                let res = match item {
                    serde_json::Value::String(s) => output_string_result(s),
                    serde_json::Value::Object(_) => output_object_result(item)
                        .or_else(|| item["text"].as_str().and_then(output_string_result)),
                    _ => None,
                };
                if res == Some(CallResult::Errored) {
                    return CallResult::Errored;
                }
            }
        }
        _ => {}
    }
    CallResult::Succeeded
}

fn output_object_result(obj: &serde_json::Value) -> Option<CallResult> {
    if obj["is_error"].as_bool() == Some(true) {
        return Some(CallResult::Errored);
    }
    if obj["ok"].as_bool() == Some(false) {
        return Some(CallResult::Errored);
    }
    if let Some(code) = obj["exit_code"]
        .as_i64()
        .or_else(|| obj["metadata"]["exit_code"].as_i64())
    {
        return Some(if code == 0 {
            CallResult::Succeeded
        } else {
            CallResult::Errored
        });
    }
    if let Some(status) = obj["status"].as_str() {
        let lower = status.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "failed" | "error" | "errored" | "cancelled" | "canceled" | "incomplete"
        ) {
            return Some(CallResult::Errored);
        }
    }
    None
}

fn output_string_result(s: &str) -> Option<CallResult> {
    let trimmed = s.trim_start();
    if trimmed.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(res) = output_object_result(&parsed) {
                return Some(res);
            }
        }
    }
    extract_exit_code_from_text(s).map(|code| {
        if code == 0 {
            CallResult::Succeeded
        } else {
            CallResult::Errored
        }
    })
}

/// Extracts an exit code from Codex `unified_exec` / shell output header lines
/// (stops at `Output:` so command stdout cannot spoof the status).
fn extract_exit_code_from_text(s: &str) -> Option<i64> {
    for raw_line in s.lines() {
        let line = raw_line.trim();
        if line == "Output:" {
            break;
        }
        for prefix in [
            "Process exited with code ",
            "Command exited with code ",
            "Exit code: ",
            "exit code: ",
        ] {
            if let Some(rest) = line.strip_prefix(prefix) {
                let token = rest.split_whitespace().next().unwrap_or("");
                if let Ok(code) = token.trim_end_matches(['.', ',', ';']).parse::<i64>() {
                    return Some(code);
                }
            }
        }
    }
    None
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
            cwd_trusted: true,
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
                    cwd_trusted: false,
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
    /// True for single-command structured calls (`exec_command`, `shell`,
    /// `local_shell_call`); false for multi-command code-mode `exec` scripts.
    cwd_trusted: bool,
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
            })
        );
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
    fn pairs_function_call_with_output_duration_result_and_cwd_trusted() {
        let mut parser = started();
        let call_line = serde_json::json!({
            "timestamp": "2026-09-01T12:00:10.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "exec_command",
                "call_id": "call_ok",
                "arguments": r#"{"cmd":"git commit -m test","workdir":"/repo"}"#
            }
        })
        .to_string();
        let out_line = serde_json::json!({
            "timestamp": "2026-09-01T12:00:12.500Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_ok",
                "output": "Chunk ID: 1\nProcess exited with code 0\nOutput:\n[main abc1234] test"
            }
        })
        .to_string();

        parser.locate(100, 11);
        let first = parser.parse(&call_line);
        assert!(
            first.calls.is_empty(),
            "call should be held until output arrives"
        );
        assert_eq!(parser.held_from(), Some(100));

        parser.locate(300, 22);
        let second = parser.parse(&out_line);
        assert_eq!(parser.held_from(), None);
        assert_eq!(second.calls.len(), 1);
        let call = &second.calls[0];
        assert_eq!(call.command.as_deref(), Some("git commit -m test"));
        assert!(call.cwd_trusted);
        assert_eq!(call.result, CallResult::Succeeded);
        assert_eq!(call.duration_ms, Some(2500));
        assert_eq!(call.origin.unwrap().offset, 100);
    }

    #[test]
    fn nonzero_exit_maps_to_errored_and_finish_flushes_unobserved() {
        let mut parser = started();
        let err_call = serde_json::json!({
            "timestamp": "2026-09-01T12:00:10.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "shell",
                "call_id": "call_err",
                "arguments": r#"{"command":["bash","-lc","git commit -m fail"]}"#
            }
        })
        .to_string();
        let err_out = serde_json::json!({
            "timestamp": "2026-09-01T12:00:11.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_err",
                "output": r#"{"output":"nothing to commit","metadata":{"exit_code":1}}"#
            }
        })
        .to_string();
        let unfinished_call = serde_json::json!({
            "timestamp": "2026-09-01T12:00:15.000Z",
            "type": "response_item",
            "payload": {
                "type": "local_shell_call",
                "call_id": "call_hanging",
                "action": { "type": "exec", "command": ["git", "commit", "-m", "wip"] }
            }
        })
        .to_string();

        parser.locate(10, 1);
        assert!(parser.parse(&err_call).calls.is_empty());
        parser.locate(20, 2);
        let paired = parser.parse(&err_out);
        assert_eq!(paired.calls.len(), 1);
        assert_eq!(paired.calls[0].result, CallResult::Errored);
        assert_eq!(paired.calls[0].duration_ms, Some(1000));
        assert!(paired.calls[0].cwd_trusted);

        parser.locate(30, 3);
        assert!(parser.parse(&unfinished_call).calls.is_empty());
        assert_eq!(parser.held_from(), Some(30));
        assert!(parser.finish(false).calls.is_empty());
        let flushed = parser.finish(true);
        assert_eq!(flushed.calls.len(), 1);
        assert_eq!(flushed.calls[0].result, CallResult::Unobserved);
        assert_eq!(flushed.calls[0].duration_ms, None);
        assert_eq!(parser.held_from(), None);
    }

    #[test]
    fn code_mode_exec_keeps_cwd_trusted_false() {
        let mut parser = started();
        let exec_call = serde_json::json!({
            "timestamp": "2026-09-01T12:00:20.000Z",
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "name": "exec",
                "call_id": "call_cm",
                "input": "await tools.exec_command({cmd:'git commit -m cm'})"
            }
        })
        .to_string();
        let exec_out = serde_json::json!({
            "timestamp": "2026-09-01T12:00:21.000Z",
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "call_cm",
                "output": "ok"
            }
        })
        .to_string();

        parser.locate(50, 5);
        assert!(parser.parse(&exec_call).calls.is_empty());
        parser.locate(80, 8);
        let paired = parser.parse(&exec_out);
        assert_eq!(paired.calls.len(), 1);
        assert!(!paired.calls[0].cwd_trusted);
        assert_eq!(paired.calls[0].result, CallResult::Succeeded);
        assert_eq!(paired.calls[0].duration_ms, Some(1000));
    }
}
