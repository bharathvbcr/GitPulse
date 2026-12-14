//! Antigravity transcripts, read as a local-first transcript source.
//!
//! Antigravity writes local session logs under `ANTIGRAVITY_HOME` and
//! `~/.gemini/{antigravity,antigravity-cli,antigravity-ide}` (or under
//! `WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT`).
//!
//! Only mutating file edits and shell commands are extracted; prompts,
//! reasoning, and assistant prose are never stored in the ledger.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{CallResult, LineOrigin, ToolCall, PENDING_MAX_AGE_MS};

/// Override environment variables for the Antigravity transcript root.
pub(crate) const ROOT_ENV: &str = "WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT";
pub(crate) const LEGACY_ROOT_ENV: &str = "GITPULSE_ANTIGRAVITY_TRANSCRIPT_ROOT";

const RESUME_FILE_BYTES: u64 = 128 << 20;
const RESUME_LINE_BYTES: u64 = 8 << 20;
const MAX_PENDING: usize = 64;

pub(super) struct AntigravitySource;

impl TranscriptSource for AntigravitySource {
    fn name(&self) -> &'static str {
        "Antigravity"
    }

    fn actor_id(&self) -> &'static str {
        "antigravity"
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
        let agy_home = std::env::var_os("ANTIGRAVITY_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let user_home = super::dirs_home();
        let candidates =
            crate::workbench::conversation::antigravity_homes_in(agy_home, user_home.as_deref());
        let mut list: Vec<SourceRoot> = candidates
            .iter()
            .filter(|dir| dir.is_dir())
            .map(|path| SourceRoot {
                path: path.clone(),
                explicit: false,
            })
            .collect();
        if list.is_empty() {
            if let Some(first) = candidates.into_iter().next() {
                list.push(SourceRoot {
                    path: first,
                    explicit: false,
                });
            }
        }
        SourceRoots { list, gap: None }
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
        first_line_is_antigravity(path)
    }

    fn open(&self, path: &Path, start: u64, budget: &mut u64) -> Option<Box<dyn RecordParser>> {
        let mut parser = AntigravityParser::for_path(path);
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

fn first_line_is_antigravity(path: &Path) -> bool {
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
    v.get("cascadeId").is_some()
        || v.get("cascade_id").is_some()
        || v.get("trajectoryId").is_some()
        || v.get("trajectory_id").is_some()
        || v.get("agy_version").is_some()
        || v.get("provider")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.eq_ignore_ascii_case("antigravity") || p.eq_ignore_ascii_case("agy"))
}

struct HeldCall {
    call: ToolCall,
    offset: u64,
}

#[derive(Default)]
struct AntigravityParser {
    session_id: String,
    cwd: String,
    version: String,
    lost: bool,
    line: Option<(u64, u64)>,
    pending: VecDeque<HeldCall>,
    newest_ms: Option<u64>,
}

impl AntigravityParser {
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
            record["cascade_id"].as_str(),
            record["cascadeId"].as_str(),
            record["trajectory_id"].as_str(),
            record["trajectoryId"].as_str(),
            record["conversation_id"].as_str(),
            payload["session_id"].as_str(),
            payload["cascade_id"].as_str(),
            payload["cascadeId"].as_str(),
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
            record["workspace_path"].as_str(),
            record["workspacePath"].as_str(),
            payload["cwd"].as_str(),
            payload["workspace_path"].as_str(),
            payload["workspacePath"].as_str(),
        ] {
            if let Some(cwd) = candidate.filter(|s| !s.is_empty()) {
                self.cwd = cwd.to_string();
                break;
            }
        }
        for candidate in [
            record["version"].as_str(),
            record["agy_version"].as_str(),
            payload["version"].as_str(),
            payload["agy_version"].as_str(),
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

impl RecordParser for AntigravityParser {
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
            .or_else(|| record["created_at"].as_str())
            .filter(|s| !s.is_empty());
        if let Some(ts) = ts {
            self.note_time(ts);
        }
        let at_ms = ts.and_then(crate::ledger::ids::parse_event_time);
        let mut out = Vec::new();
        let mut ordinal = 0usize;

        let kind = record["type"].as_str().unwrap_or_default();
        if matches!(kind, "tool_result" | "function_response" | "command_status") {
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

        // Support completed PostToolUse records written directly to an Antigravity log.
        if record["hook_event_name"].as_str() == Some("PostToolUse") || kind == "PostToolUse" {
            let Some(ts_utc) = ts else {
                out.extend(self.expire());
                return Parsed {
                    calls: out,
                    skipped: 1,
                };
            };
            if self.lost || self.session_id.is_empty() || self.cwd.is_empty() {
                out.extend(self.expire());
                return Parsed {
                    calls: out,
                    skipped: 1,
                };
            }
            let payload = record.get("payload").unwrap_or(&record);
            if let Some(mut call) =
                extract_tool_call(payload, &self.session_id, ts_utc, &self.version, &self.cwd)
            {
                call.result = classify_result(payload, &record);
                call.duration_ms = payload["duration_ms"]
                    .as_i64()
                    .or_else(|| record["duration_ms"].as_i64());
                call.origin = self.origin(0);
                out.push(call);
            }
            out.extend(self.expire());
            return Parsed {
                calls: out,
                skipped: 0,
            };
        }

        let mut raw_calls: Vec<&serde_json::Value> = Vec::new();
        if matches!(kind, "tool_call" | "tool_use" | "function_call") {
            raw_calls.push(record.get("payload").unwrap_or(&record));
        }
        if let Some(parts) = record["parts"]
            .as_array()
            .or_else(|| record["message"]["content"].as_array())
        {
            for part in parts {
                if let Some(fc) = part.get("functionCall") {
                    raw_calls.push(fc);
                } else if matches!(
                    part["type"].as_str(),
                    Some("tool_use" | "tool_call" | "function_call")
                ) {
                    raw_calls.push(part);
                } else if let Some(fr) = part.get("functionResponse") {
                    if let Some(call_id) = result_call_id(fr) {
                        let res = classify_result(fr, &record);
                        self.resolve_result(call_id, res, at_ms, &mut out);
                    }
                } else if part["type"].as_str() == Some("tool_result") {
                    if let Some(call_id) = result_call_id(part) {
                        let res = classify_result(part, &record);
                        self.resolve_result(call_id, res, at_ms, &mut out);
                    }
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
        .or_else(|| v["call_id"].as_str())
        .or_else(|| v["id"].as_str())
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
    let name = raw["name"]
        .as_str()
        .or_else(|| raw["tool_name"].as_str())
        .or_else(|| raw["tool"].as_str())?;
    let call_id = raw["call_id"]
        .as_str()
        .or_else(|| raw["tool_use_id"].as_str())
        .or_else(|| raw["id"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let owned_args: serde_json::Value;
    let args = if let Some(obj) = raw
        .get("args")
        .or_else(|| raw.get("input"))
        .or_else(|| raw.get("tool_input"))
        .or_else(|| raw.get("arguments"))
        .filter(|v| v.is_object())
    {
        obj
    } else if let Some(s) = raw.get("arguments").and_then(serde_json::Value::as_str) {
        owned_args = serde_json::from_str(s).ok()?;
        &owned_args
    } else {
        raw
    };

    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "run_command" | "bash" | "exec_command" | "shell" | "run_shell_command"
    ) {
        let cmd = args["CommandLine"]
            .as_str()
            .or_else(|| args["command"].as_str())
            .or_else(|| args["cmd"].as_str())
            .filter(|s| !s.is_empty())?;
        let workdir = args["Cwd"]
            .as_str()
            .or_else(|| args["cwd"].as_str())
            .or_else(|| args["workdir"].as_str())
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
        "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "edit_file"
            | "edit"
            | "write"
            | "notebookedit"
    ) {
        let path = args["TargetFile"]
            .as_str()
            .or_else(|| args["target_file"].as_str())
            .or_else(|| args["file_path"].as_str())
            .or_else(|| args["AbsolutePath"].as_str())
            .or_else(|| args["path"].as_str())
            .filter(|s| !s.is_empty())?;
        let absolute = if super::transcript::is_absolute_text(path) {
            path.to_string()
        } else {
            format!("{}/{path}", base_cwd.trim_end_matches('/'))
        };
        let canonical_tool = if lower.contains("write") {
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
