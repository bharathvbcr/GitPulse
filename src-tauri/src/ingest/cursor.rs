//! Cursor agent transcripts, read as a local-first transcript source.
//!
//! Cursor writes local JSONL agent transcripts under
//! `~/.cursor/projects/<workspace-slug>/agent-transcripts/<session>.jsonl`
//! (or under `CURSOR_HOME/projects` / `WAYLODE_CURSOR_TRANSCRIPT_ROOT`).
//!
//! Only mutating file edits and shell commands are extracted; prompts,
//! reasoning, and assistant prose are never stored in the ledger.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{CallResult, LineOrigin, ToolCall, PENDING_MAX_AGE_MS};

/// Override environment variables for the Cursor transcript root.
pub(crate) const ROOT_ENV: &str = "WAYLODE_CURSOR_TRANSCRIPT_ROOT";
pub(crate) const LEGACY_ROOT_ENV: &str = "GITPULSE_CURSOR_TRANSCRIPT_ROOT";

const RESUME_FILE_BYTES: u64 = 128 << 20;
const RESUME_LINE_BYTES: u64 = 8 << 20;
const MAX_PENDING: usize = 64;

pub(super) struct CursorSource;

impl TranscriptSource for CursorSource {
    fn name(&self) -> &'static str {
        "Cursor"
    }

    fn actor_id(&self) -> &'static str {
        "cursor"
    }

    fn roots(&self) -> SourceRoots {
        if let Some(path) =
            crate::env_compat::var_os_compat(ROOT_ENV, LEGACY_ROOT_ENV).filter(|p| !p.is_empty())
        {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        let home = std::env::var_os("CURSOR_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| super::dirs_home().map(|h| h.join(".cursor")));
        SourceRoots::one(home.map(|home| SourceRoot {
            path: home.join("projects"),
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

    fn recognises(&self, path: &Path) -> bool {
        first_line_is_cursor(path)
    }

    fn open(&self, path: &Path, start: u64, budget: &mut u64) -> Option<Box<dyn RecordParser>> {
        let mut parser = CursorParser::for_path(path);
        if start > RESUME_FILE_BYTES {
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
}

fn first_line_is_cursor(path: &Path) -> bool {
    use std::io::{BufRead, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(file.take(RESUME_LINE_BYTES));
    let mut line = Vec::new();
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
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    v.get("composerId").is_some()
        || v.get("composer_id").is_some()
        || v.get("cursor_version").is_some()
        || v.get("provider")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.eq_ignore_ascii_case("cursor"))
}

struct HeldCall {
    call: ToolCall,
    offset: u64,
}

#[derive(Default)]
struct CursorParser {
    session_id: String,
    cwd: String,
    version: String,
    lost: bool,
    line: Option<(u64, u64)>,
    pending: VecDeque<HeldCall>,
    newest_ms: Option<u64>,
}

impl CursorParser {
    fn for_path(path: &Path) -> Self {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string();
        Self {
            session_id: stem,
            ..Self::default()
        }
    }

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
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<serde_json::Value>(trimmed) {
                self.note_context(&record);
            }
        }
        self.lost = self.lost || read < start;
    }

    fn note_context(&mut self, record: &serde_json::Value) {
        let payload = record.get("payload").unwrap_or(record);
        for candidate in [
            record["session_id"].as_str(),
            record["sessionId"].as_str(),
            record["composerId"].as_str(),
            record["composer_id"].as_str(),
            record["conversationId"].as_str(),
            record["conversation_id"].as_str(),
            payload["session_id"].as_str(),
            payload["composerId"].as_str(),
            payload["composer_id"].as_str(),
            payload["id"].as_str().filter(|_| {
                matches!(
                    record["type"].as_str(),
                    Some("session_meta" | "session_start" | "metadata")
                )
            }),
        ] {
            if let Some(sid) = candidate.filter(|s| !s.is_empty()) {
                self.session_id = sid.to_string();
                break;
            }
        }
        for candidate in [
            record["cwd"].as_str(),
            record["workspacePath"].as_str(),
            record["workspace_path"].as_str(),
            payload["cwd"].as_str(),
            payload["workspacePath"].as_str(),
            payload["workspace_path"].as_str(),
        ] {
            if let Some(cwd) = candidate.filter(|s| !s.is_empty()) {
                self.cwd = cwd.to_string();
                break;
            }
        }
        for candidate in [
            record["version"].as_str(),
            record["cursor_version"].as_str(),
            payload["version"].as_str(),
            payload["cursor_version"].as_str(),
        ] {
            if let Some(ver) = candidate.filter(|s| !s.is_empty()) {
                self.version = ver.to_string();
                break;
            }
        }
    }

    fn origin(&self, ordinal: usize) -> Option<LineOrigin> {
        self.line.map(|(offset, digest)| LineOrigin {
            offset,
            ordinal,
            digest,
        })
    }

    fn note_time(&mut self, ts: &str) {
        if let Some(at) = crate::ledger::ids::parse_event_time(ts) {
            self.newest_ms = Some(self.newest_ms.map_or(at, |newest| newest.max(at)));
        }
    }

    fn expire(&mut self) -> Vec<ToolCall> {
        let mut out = Vec::new();
        while self.pending.len() > MAX_PENDING {
            out.extend(self.pending.pop_front().map(|held| held.call));
        }
        if let Some(newest) = self.newest_ms {
            let aged = |held: &HeldCall| {
                crate::ledger::ids::parse_event_time(&held.call.ts_utc)
                    .is_some_and(|at| newest.saturating_sub(at) > PENDING_MAX_AGE_MS)
            };
            while self.pending.front().is_some_and(aged) {
                out.extend(self.pending.pop_front().map(|held| held.call));
            }
        }
        out
    }

    fn resolve_result(
        &mut self,
        call_id: &str,
        result: CallResult,
        at_ms: Option<u64>,
        out: &mut Vec<ToolCall>,
    ) {
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].call.tool_use_id.as_deref() == Some(call_id) {
                let mut call = self.pending.remove(i).expect("index in bounds").call;
                call.result = result;
                call.duration_ms = at_ms
                    .zip(crate::ledger::ids::parse_event_time(&call.ts_utc))
                    .and_then(|(done, began)| {
                        done.checked_sub(began)
                            .and_then(|span| i64::try_from(span).ok())
                    });
                out.push(call);
            } else {
                i += 1;
            }
        }
    }

    fn emit_call(&mut self, mut call: ToolCall, ordinal: &mut usize, out: &mut Vec<ToolCall>) {
        call.origin = self.origin(*ordinal);
        *ordinal += 1;
        if call.tool_use_id.is_some() {
            if let Some(origin) = call.origin {
                self.pending.push_back(HeldCall {
                    call,
                    offset: origin.offset,
                });
                return;
            }
        }
        out.push(call);
    }
}

impl RecordParser for CursorParser {
    fn locate(&mut self, offset: u64, digest: u64) {
        self.line = Some((offset, digest));
    }

    fn held_from(&self) -> Option<u64> {
        self.pending.iter().map(|held| held.offset).min()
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

    fn parse(&mut self, line: &str) -> Parsed {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            return Parsed::skipped();
        };
        if !record.is_object() {
            return Parsed::skipped();
        }
        self.note_context(&record);
        let ts = record["timestamp"]
            .as_str()
            .or_else(|| record["ts"].as_str())
            .or_else(|| record["createdAt"].as_str())
            .filter(|s| !s.is_empty());
        if let Some(ts) = ts {
            self.note_time(ts);
        }
        let at_ms = ts.and_then(crate::ledger::ids::parse_event_time);
        let mut out = Vec::new();
        let mut ordinal = 0usize;

        // 1. Top-level tool result record.
        let kind = record["type"].as_str().unwrap_or_default();
        let role = record["role"].as_str().unwrap_or_default();
        if kind == "tool_result" || role == "tool" {
            let payload = record.get("payload").unwrap_or(&record);
            if let Some(call_id) = result_call_id(payload).or_else(|| result_call_id(&record)) {
                let res = classify_result(payload, &record);
                self.resolve_result(call_id, res, at_ms, &mut out);
            }
            out.extend(self.expire());
            return Parsed {
                calls: out,
                skipped: 0,
            };
        }

        // 2. Content-block results inside `message.content`.
        if let Some(blocks) = record["message"]["content"].as_array() {
            for block in blocks {
                if block["type"].as_str() == Some("tool_result") {
                    if let Some(call_id) = result_call_id(block) {
                        let res = classify_result(block, &record);
                        self.resolve_result(call_id, res, at_ms, &mut out);
                    }
                }
            }
        }

        // 3. Tool calls: top-level `tool_call` / `tool_use`, `tool_calls` array,
        //    or `message.content` `tool_use` blocks.
        let mut raw_calls: Vec<&serde_json::Value> = Vec::new();
        if matches!(kind, "tool_call" | "tool_use") {
            raw_calls.push(record.get("payload").unwrap_or(&record));
        }
        if let Some(arr) = record["tool_calls"]
            .as_array()
            .or_else(|| record["message"]["tool_calls"].as_array())
        {
            raw_calls.extend(arr.iter());
        }
        if let Some(blocks) = record["message"]["content"].as_array() {
            for block in blocks {
                if matches!(block["type"].as_str(), Some("tool_use" | "tool_call")) {
                    raw_calls.push(block);
                }
            }
        }

        if raw_calls.is_empty() {
            out.extend(self.expire());
            return Parsed {
                calls: out,
                skipped: 0,
            };
        }

        let Some(ts_utc) = ts else {
            out.extend(self.expire());
            return Parsed {
                calls: out,
                skipped: i64::try_from(raw_calls.len()).unwrap_or(i64::MAX),
            };
        };
        if self.lost || self.session_id.is_empty() || self.cwd.is_empty() {
            out.extend(self.expire());
            return Parsed {
                calls: out,
                skipped: i64::try_from(raw_calls.len()).unwrap_or(i64::MAX),
            };
        }

        for raw in raw_calls {
            if let Some(call) =
                extract_tool_call(raw, &self.session_id, ts_utc, &self.version, &self.cwd)
            {
                self.emit_call(call, &mut ordinal, &mut out);
            }
        }
        out.extend(self.expire());
        Parsed {
            calls: out,
            skipped: 0,
        }
    }
}

fn result_call_id(v: &serde_json::Value) -> Option<&str> {
    v["tool_use_id"]
        .as_str()
        .or_else(|| v["tool_call_id"].as_str())
        .or_else(|| v["call_id"].as_str())
        .filter(|s| !s.is_empty())
}

fn classify_result(primary: &serde_json::Value, fallback: &serde_json::Value) -> CallResult {
    for v in [primary, fallback] {
        if v["is_error"].as_bool() == Some(true) || v["isError"].as_bool() == Some(true) {
            return CallResult::Errored;
        }
        if matches!(
            v["status"].as_str(),
            Some("error" | "errored" | "failed" | "rejected")
        ) {
            return CallResult::Errored;
        }
        if let Some(code) = v["exit_code"].as_i64().or_else(|| v["exitCode"].as_i64()) {
            return if code == 0 {
                CallResult::Succeeded
            } else {
                CallResult::Errored
            };
        }
    }
    CallResult::Succeeded
}

fn extract_tool_call(
    raw: &serde_json::Value,
    session_id: &str,
    ts_utc: &str,
    version: &str,
    base_cwd: &str,
) -> Option<ToolCall> {
    let fn_obj = raw.get("function");
    let name = raw["name"]
        .as_str()
        .or_else(|| raw["tool"].as_str())
        .or_else(|| fn_obj.and_then(|f| f["name"].as_str()))?;
    let call_id = raw["id"]
        .as_str()
        .or_else(|| raw["call_id"].as_str())
        .or_else(|| raw["tool_use_id"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let owned_args: serde_json::Value;
    let args = if let Some(obj) = raw.get("input").filter(|v| v.is_object()) {
        obj
    } else if let Some(obj) = raw.get("arguments").filter(|v| v.is_object()) {
        obj
    } else if let Some(s) = raw
        .get("arguments")
        .and_then(serde_json::Value::as_str)
        .or_else(|| fn_obj.and_then(|f| f["arguments"].as_str()))
    {
        owned_args = serde_json::from_str(s).ok()?;
        &owned_args
    } else {
        raw
    };

    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "bash" | "shell" | "run_terminal_cmd" | "run_command" | "exec_command" | "terminal"
    ) {
        let cmd = args["command"]
            .as_str()
            .or_else(|| args["cmd"].as_str())
            .filter(|s| !s.is_empty())?;
        let workdir = args["workdir"]
            .as_str()
            .or_else(|| args["cwd"].as_str())
            .or_else(|| args["working_directory"].as_str())
            .filter(|s| !s.is_empty());
        let cwd = match workdir {
            Some(dir) if super::transcript::is_absolute_text(dir) => dir.to_string(),
            Some(dir) => format!("{}/{dir}", base_cwd.trim_end_matches('/')),
            None => base_cwd.to_string(),
        };
        return Some(ToolCall {
            session_id: session_id.to_string(),
            ts_utc: ts_utc.to_string(),
            version: version.to_string(),
            cwd,
            git_branch: None,
            tool: "Bash".to_string(),
            file_path: None,
            command: Some(cmd.to_string()),
            tool_use_id: call_id,
            cwd_trusted: true,
            ..ToolCall::default()
        });
    }

    if matches!(
        lower.as_str(),
        "edit"
            | "write"
            | "strreplace"
            | "str_replace"
            | "edit_file"
            | "write_to_file"
            | "create_file"
            | "delete_file"
            | "notebookedit"
    ) {
        let path = args["file_path"]
            .as_str()
            .or_else(|| args["path"].as_str())
            .or_else(|| args["target_file"].as_str())
            .or_else(|| args["target_path"].as_str())
            .filter(|s| !s.is_empty())?;
        let absolute = if super::transcript::is_absolute_text(path) {
            path.to_string()
        } else {
            format!("{}/{path}", base_cwd.trim_end_matches('/'))
        };
        let canonical_tool = if lower.contains("write") || lower.contains("create") {
            "Write"
        } else {
            "Edit"
        };
        return Some(ToolCall {
            session_id: session_id.to_string(),
            ts_utc: ts_utc.to_string(),
            version: version.to_string(),
            cwd: base_cwd.to_string(),
            git_branch: None,
            tool: canonical_tool.to_string(),
            file_path: Some(absolute),
            command: None,
            tool_use_id: call_id,
            cwd_trusted: true,
            ..ToolCall::default()
        });
    }

    None
}
