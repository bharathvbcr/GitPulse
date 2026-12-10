//! Cursor agent transcripts, read as an optional transcript source.
//!
//! Cursor stores local agent session transcripts as JSONL files under
//! `~/.cursor/projects/<workspace-slug>/agent-transcripts/*.jsonl` (or under
//! `CURSOR_HOME` / `WAYLODE_CURSOR_TRANSCRIPT_ROOT` when overridden).
//!
//! Only mutating tool calls (file edits and shell commands) are extracted into
//! [`ToolCall`] records; prompts, reasoning, and assistant prose are never kept.
//! Unrecognised schema versions and malformed records increment
//! `CatchUp::skipped_lines` rather than silently failing or crashing ingest.

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{is_absolute_text, ToolCall};

/// Environment override for the Cursor transcript root (preferred).
pub(crate) const ROOT_ENV: &str = "WAYLODE_CURSOR_TRANSCRIPT_ROOT";
/// Legacy environment override for the Cursor transcript root.
pub(crate) const LEGACY_ROOT_ENV: &str = "GITPULSE_CURSOR_TRANSCRIPT_ROOT";

/// Maximum bytes replayed from the start of a resumed file to recover session
/// context (`conversation_id`/`session_id`, `cwd`/`workspace_roots`, `cursor_version`).
const RESUME_FILE_BYTES: u64 = 128 << 20;

/// Maximum length of one line inspected during resume recovery or recognition.
const RESUME_LINE_BYTES: u64 = 8 << 20;

pub(super) struct CursorSource;

impl TranscriptSource for CursorSource {
    fn name(&self) -> &'static str {
        "Cursor"
    }

    fn actor_id(&self) -> &'static str {
        "cursor"
    }

    fn roots(&self) -> SourceRoots {
        if let Some(path) = crate::env_compat::var_os_compat(ROOT_ENV, LEGACY_ROOT_ENV) {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        let cursor_home = std::env::var_os("CURSOR_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| super::dirs_home().map(|home| home.join(".cursor")));
        let Some(cursor_home) = cursor_home else {
            return SourceRoots::default();
        };

        let candidates = [
            cursor_home.join("projects"),
            cursor_home.join("agent-transcripts"),
        ];
        let mut list = Vec::new();
        let mut seen = Vec::new();
        for path in &candidates {
            if matches!(std::fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                && std::fs::symlink_metadata(path).is_err()
            {
                continue;
            }
            let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            list.push(SourceRoot {
                path: path.clone(),
                explicit: false,
            });
        }
        if list.is_empty() {
            list.push(SourceRoot {
                path: cursor_home.join("projects"),
                explicit: false,
            });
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
        first_line_is_cursor(path)
    }

    fn open(
        &self,
        path: &Path,
        start: u64,
        _saved_state: Option<&str>,
        budget: &mut u64,
    ) -> Option<Box<dyn RecordParser>> {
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

/// Returns `true` when the first non-blank JSON line of `path` carries
/// Cursor-specific markers (`cursor_version`, `cursorVersion`, `composerId`,
/// or `conversation_id` paired with `workspace_roots`).
fn first_line_is_cursor(path: &Path) -> bool {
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
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.contains_key("cursor_version")
        || obj.contains_key("cursorVersion")
        || obj.contains_key("composerId")
        || (obj.contains_key("conversation_id") && obj.contains_key("workspace_roots"))
        || obj.get("host").and_then(Value::as_str) == Some("cursor")
}

/// Checks whether a record's optional `schema_version` / `schemaVersion` is
/// supported by this parser (absent or major version `1`).
fn schema_version_supported(value: &Value) -> bool {
    let Some(ver) = value
        .get("schema_version")
        .or_else(|| value.get("schemaVersion"))
    else {
        return true;
    };
    if ver.is_null() {
        return true;
    }
    if let Some(n) = ver.as_u64() {
        return n == 1;
    }
    if let Some(s) = ver.as_str() {
        let trimmed = s.trim().trim_start_matches('v');
        return trimmed == "1" || trimmed.starts_with("1.");
    }
    false
}

/// Context-carrying parser for one Cursor JSONL transcript file.
#[derive(Default)]
struct CursorParser {
    session_id: String,
    cwd: String,
    version: String,
    git_branch: Option<String>,
    /// True when mid-file resume could not replay the file's prefix.
    lost: bool,
}

const CONTEXT_TYPES: &[&str] = &[
    "session_meta",
    "session_start",
    "sessionStart",
    "workspace_context",
    "turn_context",
];

const INERT_TYPES: &[&str] = &[
    "user",
    "system",
    "thinking",
    "reasoning",
    "tool_result",
    "toolResult",
    "session_end",
    "sessionEnd",
    "stop",
    "status",
    "metadata",
];

const CALL_TYPES: &[&str] = &[
    "assistant",
    "tool_call",
    "toolCall",
    "tool_use",
    "preToolUse",
    "postToolUse",
    "beforeShellExecution",
    "afterFileEdit",
];

impl CursorParser {
    fn for_path(path: &Path) -> Self {
        let fallback_session = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        Self {
            session_id: fallback_session,
            ..Self::default()
        }
    }

    fn recover(&mut self, path: &Path, start: u64) {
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
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                self.note_context(&value);
            }
        }
        self.lost = self.lost || read < start;
    }

    fn note_context(&mut self, value: &Value) {
        let payload = value.get("payload").unwrap_or(value);
        for candidate in [value, payload] {
            if let Some(sid) = non_empty_str(candidate, "conversation_id")
                .or_else(|| non_empty_str(candidate, "session_id"))
                .or_else(|| non_empty_str(candidate, "sessionId"))
                .or_else(|| non_empty_str(candidate, "composerId"))
            {
                self.session_id = sid.to_string();
            }
            if let Some(cwd) = extract_cwd(candidate) {
                self.cwd = cwd;
            }
            if let Some(ver) = non_empty_str(candidate, "cursor_version")
                .or_else(|| non_empty_str(candidate, "cursorVersion"))
                .or_else(|| non_empty_str(candidate, "version"))
            {
                self.version = ver.to_string();
            }
            if let Some(branch) = non_empty_str(candidate, "git_branch")
                .or_else(|| non_empty_str(candidate, "gitBranch"))
                .or_else(|| non_empty_str(candidate, "branch"))
            {
                self.git_branch = Some(branch.to_string());
            }
        }
    }
}

impl RecordParser for CursorParser {
    fn parse(&mut self, line: &str) -> Parsed {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Parsed::skipped();
        };
        if !value.is_object() {
            return Parsed::skipped();
        }
        if !schema_version_supported(&value) {
            return Parsed::skipped();
        }

        self.note_context(&value);

        let kind = non_empty_str(&value, "type")
            .or_else(|| non_empty_str(&value, "role"))
            .or_else(|| non_empty_str(&value, "hook_event_name"));

        if let Some(kind) = kind {
            if CONTEXT_TYPES.contains(&kind) || INERT_TYPES.contains(&kind) {
                return Parsed::nothing();
            }
            if !CALL_TYPES.contains(&kind) {
                return Parsed::skipped();
            }
        } else if value.get("tool_name").is_none()
            && value.get("tool_calls").is_none()
            && value.get("message").is_none()
        {
            return Parsed::skipped();
        }

        let ts_utc = non_empty_str(&value, "timestamp")
            .or_else(|| non_empty_str(&value, "ts_utc"))
            .or_else(|| non_empty_str(&value, "created_at"))
            .or_else(|| non_empty_str(&value, "ts"));
        let record_cwd = extract_cwd(&value).unwrap_or_else(|| self.cwd.clone());
        let session_id = non_empty_str(&value, "conversation_id")
            .or_else(|| non_empty_str(&value, "session_id"))
            .or_else(|| non_empty_str(&value, "sessionId"))
            .or_else(|| non_empty_str(&value, "composerId"))
            .map(str::to_string)
            .unwrap_or_else(|| self.session_id.clone());

        let mut parsed = Parsed::default();
        let mut saw_container = false;

        // Shape A: `message.content` or top-level `content` array of blocks (`type == "tool_use"`).
        let content_blocks = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .or_else(|| value.get("content").and_then(Value::as_array));
        if let Some(blocks) = content_blocks {
            saw_container = true;
            for block in blocks {
                if non_empty_str(block, "type") != Some("tool_use")
                    && non_empty_str(block, "type") != Some("tool_call")
                {
                    continue;
                }
                self.collect_call_object(block, &session_id, &record_cwd, ts_utc, &mut parsed);
            }
        }

        // Shape B: `tool_calls` array (OpenAI / Cursor composer shape).
        if let Some(tool_calls) = value
            .get("tool_calls")
            .or_else(|| value.get("message").and_then(|m| m.get("tool_calls")))
            .and_then(Value::as_array)
        {
            saw_container = true;
            for tc in tool_calls {
                self.collect_call_object(tc, &session_id, &record_cwd, ts_utc, &mut parsed);
            }
        }

        // Shape C: Direct top-level tool-call record (`tool_name` + `tool_input`/`input`/`args`).
        if !saw_container
            && (non_empty_str(&value, "tool_name").is_some()
                || non_empty_str(&value, "name").is_some())
        {
            self.collect_call_object(&value, &session_id, &record_cwd, ts_utc, &mut parsed);
        }

        parsed
    }
}

impl CursorParser {
    fn collect_call_object(
        &self,
        call_obj: &Value,
        session_id: &str,
        record_cwd: &str,
        ts_utc: Option<&str>,
        parsed: &mut Parsed,
    ) {
        let func = call_obj.get("function");
        let Some(name) = non_empty_str(call_obj, "name")
            .or_else(|| non_empty_str(call_obj, "tool_name"))
            .or_else(|| func.and_then(|f| non_empty_str(f, "name")))
        else {
            parsed.skipped += 1;
            return;
        };

        let Some(kind) = classify_tool(name) else {
            return;
        };

        let (Some(ts_utc), false) = (ts_utc, session_id.is_empty() || self.lost) else {
            parsed.skipped += 1;
            return;
        };

        // `arguments` may be a JSON-encoded string (OpenAI-style) or an object.
        let parsed_args: Option<Value>;
        let args_ref: &Value = if let Some(input) = call_obj
            .get("input")
            .or_else(|| call_obj.get("tool_input"))
            .or_else(|| call_obj.get("args"))
        {
            input
        } else if let Some(raw_args) = call_obj
            .get("arguments")
            .or_else(|| func.and_then(|f| f.get("arguments")))
        {
            if let Some(text) = raw_args.as_str() {
                match serde_json::from_str::<Value>(text) {
                    Ok(v) => {
                        parsed_args = Some(v);
                        parsed_args.as_ref().unwrap()
                    }
                    Err(_) => {
                        parsed.skipped += 1;
                        return;
                    }
                }
            } else {
                raw_args
            }
        } else {
            call_obj
        };

        let tool_use_id = non_empty_str(call_obj, "id")
            .or_else(|| non_empty_str(call_obj, "tool_use_id"))
            .map(str::to_string);

        match kind {
            ToolKind::File(canonical_tool) => {
                let Some(raw_path) = non_empty_str(args_ref, "file_path")
                    .or_else(|| non_empty_str(args_ref, "target_file"))
                    .or_else(|| non_empty_str(args_ref, "path"))
                    .or_else(|| non_empty_str(args_ref, "relative_workspace_path"))
                    .or_else(|| non_empty_str(args_ref, "notebook_path"))
                else {
                    parsed.skipped += 1;
                    return;
                };
                let abs_path = if is_absolute_text(raw_path) {
                    raw_path.to_string()
                } else if !record_cwd.is_empty() {
                    format!("{}/{raw_path}", record_cwd.trim_end_matches('/'))
                } else {
                    parsed.skipped += 1;
                    return;
                };
                parsed.calls.push(ToolCall {
                    session_id: session_id.to_string(),
                    ts_utc: ts_utc.to_string(),
                    version: self.version.clone(),
                    cwd: record_cwd.to_string(),
                    git_branch: self.git_branch.clone(),
                    tool: canonical_tool.to_string(),
                    file_path: Some(abs_path),
                    command: None,
                    tool_use_id,
                    ..ToolCall::default()
                });
            }
            ToolKind::Command => {
                let Some(command) = non_empty_str(args_ref, "command")
                    .or_else(|| non_empty_str(args_ref, "cmd"))
                    .or_else(|| non_empty_str(args_ref, "command_line"))
                else {
                    parsed.skipped += 1;
                    return;
                };
                let cmd_cwd = non_empty_str(args_ref, "working_directory")
                    .or_else(|| non_empty_str(args_ref, "workdir"))
                    .or_else(|| non_empty_str(args_ref, "cwd"))
                    .map(|dir| {
                        if is_absolute_text(dir) || record_cwd.is_empty() {
                            dir.to_string()
                        } else {
                            format!("{}/{dir}", record_cwd.trim_end_matches('/'))
                        }
                    })
                    .unwrap_or_else(|| record_cwd.to_string());
                if cmd_cwd.is_empty() {
                    parsed.skipped += 1;
                    return;
                }
                parsed.calls.push(ToolCall {
                    session_id: session_id.to_string(),
                    ts_utc: ts_utc.to_string(),
                    version: self.version.clone(),
                    cwd: cmd_cwd,
                    git_branch: self.git_branch.clone(),
                    tool: "Bash".to_string(),
                    file_path: None,
                    command: Some(command.to_string()),
                    tool_use_id,
                    ..ToolCall::default()
                });
            }
        }
    }
}

enum ToolKind {
    File(&'static str),
    Command,
}

fn classify_tool(name: &str) -> Option<ToolKind> {
    match name {
        "Write" | "write_file" | "create_file" => Some(ToolKind::File("Write")),
        "NotebookEdit" => Some(ToolKind::File("NotebookEdit")),
        "Edit" | "edit_file" | "search_replace" | "StrReplace" | "MultiEdit" | "apply_patch"
        | "delete_file" | "Delete" => Some(ToolKind::File("Edit")),
        "Shell"
        | "Bash"
        | "run_terminal_cmd"
        | "run_terminal_command"
        | "execute_command"
        | "terminal" => Some(ToolKind::Command),
        _ => None,
    }
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_cwd(value: &Value) -> Option<String> {
    if let Some(cwd) = non_empty_str(value, "cwd")
        .or_else(|| non_empty_str(value, "workspace_root"))
        .or_else(|| non_empty_str(value, "workspaceRoot"))
    {
        return Some(cwd.to_string());
    }
    value
        .get("workspace_roots")
        .or_else(|| value.get("workspaceRoots"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find_map(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{ingest_transcripts, source::TranscriptSource};
    use crate::ledger;

    fn cursor_meta(session: &str, cwd: &str) -> String {
        serde_json::json!({
            "type": "session_meta",
            "schema_version": 1,
            "conversation_id": session,
            "workspace_roots": [cwd],
            "cursor_version": "0.51.2",
            "git_branch": "main"
        })
        .to_string()
    }

    fn cursor_assistant_tool(
        session: &str,
        ts: &str,
        tool: &str,
        input: serde_json::Value,
    ) -> String {
        serde_json::json!({
            "role": "assistant",
            "schema_version": 1,
            "conversation_id": session,
            "timestamp": ts,
            "message": {
                "content": [
                    { "type": "text", "text": "updating file" },
                    { "type": "tool_use", "id": "tu-1", "name": tool, "input": input }
                ]
            }
        })
        .to_string()
    }

    #[test]
    fn cursor_source_flags_respect_optional_contract() {
        assert!(CursorSource.optional());
        assert!(!CursorSource.legacy_floor());
        assert_eq!(CursorSource.actor_id(), "cursor");
        assert_eq!(CursorSource.name(), "Cursor");
    }

    #[test]
    fn absent_cursor_default_dirs_produce_zero_warnings_and_walk_complete() {
        let serial = crate::test_support::env::env_serial();
        let home = tempfile::tempdir().unwrap();
        let claude_root = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_str().unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", home.path())
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path());

        let out = ingest_transcripts(repo_str);
        assert_eq!(out.walk_complete, Some(true), "{out:?}");
        assert!(out.error.is_empty(), "{out:?}");
        assert_eq!(out.skipped_lines, 0, "{out:?}");
    }

    #[test]
    fn cursor_ingests_mutating_calls_idempotently_and_counts_unrecognized_schema() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let cursor_root = tempfile::tempdir().unwrap();
        let slug_dir = cursor_root
            .path()
            .join("my-project")
            .join("agent-transcripts");
        std::fs::create_dir_all(&slug_dir).unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_str().unwrap();

        let lines = [
            cursor_meta("cur-sess-1", repo_str),
            cursor_assistant_tool(
                "cur-sess-1",
                "2026-10-02T11:00:01Z",
                "StrReplace",
                serde_json::json!({ "file_path": format!("{repo_str}/src/router.ts") }),
            ),
            serde_json::json!({
                "type": "tool_call",
                "schema_version": 1,
                "conversation_id": "cur-sess-1",
                "timestamp": "2026-10-02T11:00:02Z",
                "tool_name": "Shell",
                "tool_input": { "command": "bun test" }
            })
            .to_string(),
            // Read-only tool must be ignored.
            cursor_assistant_tool(
                "cur-sess-1",
                "2026-10-02T11:00:03Z",
                "Read",
                serde_json::json!({ "file_path": format!("{repo_str}/package.json") }),
            ),
            // Unrecognised schema version must increment skipped_lines.
            serde_json::json!({
                "role": "assistant",
                "schema_version": 2,
                "conversation_id": "cur-sess-1",
                "timestamp": "2026-10-02T11:00:04Z",
                "message": { "content": [{ "type": "tool_use", "name": "Write", "input": { "file_path": format!("{repo_str}/src/v2.ts") } }] }
            })
            .to_string(),
        ]
        .join("\n");
        let transcript_file = slug_dir.join("cur-sess-1.jsonl");
        std::fs::write(&transcript_file, format!("{lines}\n")).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set(ROOT_ENV, cursor_root.path());

        let first = ingest_transcripts(repo_str);
        assert_eq!(first.recorded, 2, "{first:?}");
        assert_eq!(first.skipped_lines, 1, "{first:?}");
        assert_eq!(first.walk_complete, Some(true), "{first:?}");
        assert!(first.error.is_empty(), "{first:?}");

        let rows = ledger::tail(repo_str, 0, 50).unwrap();
        let cursor_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.actor_id.as_deref() == Some("cursor"))
            .collect();
        assert_eq!(cursor_rows.len(), 2, "{cursor_rows:?}");
        assert!(cursor_rows
            .iter()
            .any(|r| r.object.as_deref() == Some(&format!("{repo_str}/src/router.ts"))));
        assert!(cursor_rows
            .iter()
            .any(|r| r.object.as_deref() == Some("bun test")));

        // Idempotent replay: zero new rows, zero duplicates.
        let second = ingest_transcripts(repo_str);
        assert_eq!(second.recorded, 0, "{second:?}");
        assert_eq!(second.duplicates_refused, 0, "{second:?}");

        // Appending a new line resumes from byte offset and recovers meta context.
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript_file)
            .unwrap();
        writeln!(
            f,
            "{}",
            cursor_assistant_tool(
                "cur-sess-1",
                "2026-10-02T11:00:05Z",
                "Write",
                serde_json::json!({ "relative_workspace_path": "src/new_file.ts" }),
            )
        )
        .unwrap();
        drop(f);

        let third = ingest_transcripts(repo_str);
        assert_eq!(third.recorded, 1, "{third:?}");
        let rows_after = ledger::tail(repo_str, 0, 50).unwrap();
        assert!(rows_after.iter().any(|r| {
            r.actor_id.as_deref() == Some("cursor")
                && r.object.as_deref() == Some(&format!("{repo_str}/src/new_file.ts"))
        }));
    }

    #[cfg(unix)]
    #[test]
    fn cursor_refuses_symlinks_outside_root() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let cursor_root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_str().unwrap();

        let escaped = outside.path().join("escaped.jsonl");
        std::fs::write(
            &escaped,
            format!(
                "{}\n{}\n",
                cursor_meta("cur-esc", repo_str),
                cursor_assistant_tool(
                    "cur-esc",
                    "2026-10-02T11:00:01Z",
                    "Write",
                    serde_json::json!({ "file_path": format!("{repo_str}/src/escaped.ts") }),
                )
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&escaped, cursor_root.path().join("link.jsonl")).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set(ROOT_ENV, cursor_root.path());

        let out = ingest_transcripts(repo_str);
        assert_eq!(out.recorded, 0, "{out:?}");
        assert_eq!(out.refused_outside_corpus, 1, "{out:?}");
    }
}
