//! Antigravity (`agy`) transcripts, read as an optional transcript source.
//!
//! Antigravity stores session artifacts and transcripts under the directories
//! returned by [`crate::workbench::conversation::antigravity_homes`]
//! (`ANTIGRAVITY_HOME`, `~/.gemini/antigravity`, `~/.gemini/antigravity-cli`,
//! `~/.gemini/antigravity-ide`).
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

/// Environment override for the Antigravity transcript root (preferred).
pub(crate) const ROOT_ENV: &str = "WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT";
/// Legacy environment override for the Antigravity transcript root.
pub(crate) const LEGACY_ROOT_ENV: &str = "GITPULSE_ANTIGRAVITY_TRANSCRIPT_ROOT";

/// Maximum Antigravity roots walked in one pass.
const MAX_ANTIGRAVITY_ROOTS: usize = 16;

/// Maximum bytes replayed from the start of a resumed file to recover session
/// context (`conversationId`, `workspacePaths`/`cwd`, `version`).
const RESUME_FILE_BYTES: u64 = 128 << 20;

/// Maximum length of one line inspected during resume recovery or recognition.
const RESUME_LINE_BYTES: u64 = 8 << 20;

pub(super) struct AntigravitySource;

impl TranscriptSource for AntigravitySource {
    fn name(&self) -> &'static str {
        "Antigravity"
    }

    fn actor_id(&self) -> &'static str {
        "antigravity"
    }

    fn roots(&self) -> SourceRoots {
        if let Some(path) = crate::env_compat::var_os_compat(ROOT_ENV, LEGACY_ROOT_ENV) {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        let agy_home = std::env::var_os("ANTIGRAVITY_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let home = super::dirs_home();
        let homes = crate::workbench::conversation::antigravity_homes_in(agy_home, home.as_deref());
        let mut list = Vec::new();
        let mut skipped = 0usize;
        for dir in homes {
            if list.len() == MAX_ANTIGRAVITY_ROOTS {
                skipped += 1;
                continue;
            }
            list.push(SourceRoot {
                path: dir,
                explicit: false,
            });
        }
        let gap = if skipped > 0 {
            Some(format!(
                "{skipped} more Antigravity home directories than the {MAX_ANTIGRAVITY_ROOTS} read per pass; their transcripts were not read"
            ))
        } else {
            None
        };
        SourceRoots { list, gap }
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

    fn open(
        &self,
        path: &Path,
        start: u64,
        _saved_state: Option<&str>,
        budget: &mut u64,
    ) -> Option<Box<dyn RecordParser>> {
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

/// Returns `true` when the first non-blank JSON line of `path` carries
/// Antigravity-specific markers (`conversationId`, `toolCall`, `agyVersion`,
/// `antigravityVersion`, or `host == "antigravity"`).
fn first_line_is_antigravity(path: &Path) -> bool {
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
    obj.contains_key("conversationId")
        || obj.contains_key("toolCall")
        || obj.contains_key("agyVersion")
        || obj.contains_key("antigravityVersion")
        || obj.get("host").and_then(Value::as_str) == Some("antigravity")
}

/// Checks whether a record's optional `schemaVersion` / `schema_version` is
/// supported by this parser (absent or major version `1`).
fn schema_version_supported(value: &Value) -> bool {
    let Some(ver) = value
        .get("schemaVersion")
        .or_else(|| value.get("schema_version"))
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

/// Context-carrying parser for one Antigravity JSONL transcript file.
#[derive(Default)]
struct AntigravityParser {
    session_id: String,
    cwd: String,
    version: String,
    git_branch: Option<String>,
    /// True when mid-file resume could not replay the file's prefix.
    lost: bool,
}

/// Record `type` values that cannot hold mutating tool calls.
const INERT_TYPES: &[&str] = &[
    "user",
    "assistant_text",
    "thinking",
    "reasoning",
    "tool_result",
    "toolResult",
    "heartbeat",
    "status",
    "stop",
    "Stop",
    "PreInvocation",
    "metadata",
];

/// Record `type` values that carry session/workspace context only.
const CONTEXT_TYPES: &[&str] = &[
    "session_meta",
    "conversation_meta",
    "turn_context",
    "workspace_context",
    "sessionStart",
    "SessionStart",
];

/// Record `type` values that may carry mutating tool calls.
const CALL_TYPES: &[&str] = &[
    "tool_call",
    "toolCall",
    "tool_use",
    "invocation",
    "assistant",
    "PreToolUse",
    "PostToolUse",
    "preToolUse",
    "postToolUse",
];

impl AntigravityParser {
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
            if let Some(sid) = non_empty_str(candidate, "conversationId")
                .or_else(|| non_empty_str(candidate, "sessionId"))
                .or_else(|| non_empty_str(candidate, "session_id"))
                .or_else(|| non_empty_str(candidate, "id"))
            {
                self.session_id = sid.to_string();
            }
            if let Some(cwd) = extract_cwd(candidate) {
                self.cwd = cwd;
            }
            if let Some(ver) = non_empty_str(candidate, "agyVersion")
                .or_else(|| non_empty_str(candidate, "antigravityVersion"))
                .or_else(|| non_empty_str(candidate, "version"))
            {
                self.version = ver.to_string();
            }
            if let Some(branch) = non_empty_str(candidate, "gitBranch")
                .or_else(|| non_empty_str(candidate, "git_branch"))
                .or_else(|| non_empty_str(candidate, "branch"))
            {
                self.git_branch = Some(branch.to_string());
            }
        }
    }
}

impl RecordParser for AntigravityParser {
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
            .or_else(|| non_empty_str(&value, "event"))
            .or_else(|| non_empty_str(&value, "hookEventName"));

        if let Some(kind) = kind {
            if CONTEXT_TYPES.contains(&kind) || INERT_TYPES.contains(&kind) {
                return Parsed::nothing();
            }
            if !CALL_TYPES.contains(&kind) {
                return Parsed::skipped();
            }
        } else if value.get("toolCall").is_none() && value.get("toolCalls").is_none() {
            return Parsed::skipped();
        }

        let ts_utc = non_empty_str(&value, "timestamp")
            .or_else(|| non_empty_str(&value, "ts_utc"))
            .or_else(|| non_empty_str(&value, "ts"));
        let record_cwd = extract_cwd(&value).unwrap_or_else(|| self.cwd.clone());
        let session_id = non_empty_str(&value, "conversationId")
            .or_else(|| non_empty_str(&value, "sessionId"))
            .or_else(|| non_empty_str(&value, "session_id"))
            .map(str::to_string)
            .unwrap_or_else(|| self.session_id.clone());

        let mut call_objs: Vec<&Value> = Vec::new();
        if let Some(tc) = value.get("toolCall") {
            call_objs.push(tc);
        }
        if let Some(list) = value.get("toolCalls").and_then(Value::as_array) {
            call_objs.extend(list.iter());
        }
        if call_objs.is_empty()
            && (non_empty_str(&value, "tool_name").is_some()
                || non_empty_str(&value, "name").is_some())
        {
            call_objs.push(&value);
        }

        if call_objs.is_empty() {
            return Parsed::nothing();
        }

        let mut parsed = Parsed::default();
        for call_obj in call_objs {
            match self.parse_call_object(call_obj, &session_id, &record_cwd, ts_utc) {
                CallOutcome::Ignored => {}
                CallOutcome::Skipped => parsed.skipped += 1,
                CallOutcome::Call(call) => parsed.calls.push(*call),
            }
        }
        parsed
    }
}

enum CallOutcome {
    Ignored,
    Skipped,
    Call(Box<ToolCall>),
}

impl AntigravityParser {
    fn parse_call_object(
        &self,
        call_obj: &Value,
        session_id: &str,
        record_cwd: &str,
        ts_utc: Option<&str>,
    ) -> CallOutcome {
        let Some(name) = non_empty_str(call_obj, "name")
            .or_else(|| non_empty_str(call_obj, "tool_name"))
            .or_else(|| non_empty_str(call_obj, "toolName"))
        else {
            return CallOutcome::Skipped;
        };

        let Some(kind) = classify_tool(name) else {
            return CallOutcome::Ignored;
        };

        let (Some(ts_utc), false) = (ts_utc, session_id.is_empty() || self.lost) else {
            return CallOutcome::Skipped;
        };

        let args = call_obj
            .get("args")
            .or_else(|| call_obj.get("tool_input"))
            .or_else(|| call_obj.get("input"))
            .unwrap_or(call_obj);

        let tool_use_id = non_empty_str(call_obj, "id")
            .or_else(|| non_empty_str(call_obj, "tool_use_id"))
            .map(str::to_string);

        match kind {
            ToolKind::File(canonical_tool) => {
                let Some(raw_path) = non_empty_str(args, "Path")
                    .or_else(|| non_empty_str(args, "TargetFile"))
                    .or_else(|| non_empty_str(args, "file_path"))
                    .or_else(|| non_empty_str(args, "path"))
                    .or_else(|| non_empty_str(args, "notebook_path"))
                else {
                    return CallOutcome::Skipped;
                };
                let abs_path = if is_absolute_text(raw_path) {
                    raw_path.to_string()
                } else if !record_cwd.is_empty() {
                    format!("{}/{raw_path}", record_cwd.trim_end_matches('/'))
                } else {
                    return CallOutcome::Skipped;
                };
                CallOutcome::Call(Box::new(ToolCall {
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
                }))
            }
            ToolKind::Command => {
                let Some(command) = non_empty_str(args, "CommandLine")
                    .or_else(|| non_empty_str(args, "command"))
                    .or_else(|| non_empty_str(args, "cmd"))
                else {
                    return CallOutcome::Skipped;
                };
                let cmd_cwd = non_empty_str(args, "Cwd")
                    .or_else(|| non_empty_str(args, "cwd"))
                    .or_else(|| non_empty_str(args, "workdir"))
                    .or_else(|| non_empty_str(args, "working_directory"))
                    .map(|dir| {
                        if is_absolute_text(dir) || record_cwd.is_empty() {
                            dir.to_string()
                        } else {
                            format!("{}/{dir}", record_cwd.trim_end_matches('/'))
                        }
                    })
                    .unwrap_or_else(|| record_cwd.to_string());
                if cmd_cwd.is_empty() {
                    return CallOutcome::Skipped;
                }
                CallOutcome::Call(Box::new(ToolCall {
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
                }))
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
        "write_file" | "write_to_file" | "create_file" | "Write" => Some(ToolKind::File("Write")),
        "NotebookEdit" => Some(ToolKind::File("NotebookEdit")),
        "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "multi_edit"
        | "Edit"
        | "MultiEdit"
        | "delete_file"
        | "apply_patch" => Some(ToolKind::File("Edit")),
        "run_command" | "run_shell_command" | "execute_command" | "shell" | "Bash"
        | "terminal_command" => Some(ToolKind::Command),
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
        .or_else(|| non_empty_str(value, "workspacePath"))
        .or_else(|| non_empty_str(value, "workspace_path"))
    {
        return Some(cwd.to_string());
    }
    value
        .get("workspacePaths")
        .or_else(|| value.get("workspace_paths"))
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

    fn agy_meta(session: &str, cwd: &str) -> String {
        serde_json::json!({
            "type": "conversation_meta",
            "schemaVersion": "1.0",
            "conversationId": session,
            "workspacePaths": [cwd],
            "agyVersion": "1.4.2",
            "gitBranch": "main"
        })
        .to_string()
    }

    fn agy_tool_call(
        session: &str,
        ts: &str,
        name: &str,
        args: serde_json::Value,
        cwd: Option<&str>,
    ) -> String {
        let mut obj = serde_json::json!({
            "type": "toolCall",
            "schemaVersion": "1.0",
            "conversationId": session,
            "timestamp": ts,
            "toolCall": {
                "id": "tc-1",
                "name": name,
                "args": args
            }
        });
        if let Some(cwd) = cwd {
            obj["cwd"] = serde_json::json!(cwd);
        }
        obj.to_string()
    }

    #[test]
    fn antigravity_source_flags_and_discovery_respect_optional_contract() {
        assert!(AntigravitySource.optional());
        assert!(!AntigravitySource.legacy_floor());
        assert_eq!(AntigravitySource.actor_id(), "antigravity");
        assert_eq!(AntigravitySource.name(), "Antigravity");
    }

    #[test]
    fn absent_antigravity_default_dirs_produce_zero_warnings_and_walk_complete() {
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
    fn antigravity_ingests_mutating_calls_idempotently_and_counts_unrecognized_schema() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let agy_root = tempfile::tempdir().unwrap();
        let conv_dir = agy_root.path().join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_str().unwrap();

        let lines = [
            agy_meta("agy-sess-1", repo_str),
            agy_tool_call(
                "agy-sess-1",
                "2026-10-01T10:00:01Z",
                "write_file",
                serde_json::json!({ "Path": format!("{repo_str}/src/auth.rs") }),
                None,
            ),
            agy_tool_call(
                "agy-sess-1",
                "2026-10-01T10:00:02Z",
                "run_command",
                serde_json::json!({ "CommandLine": "cargo test --lib" }),
                None,
            ),
            // Read-only tool must be ignored (neither recorded nor skipped).
            agy_tool_call(
                "agy-sess-1",
                "2026-10-01T10:00:03Z",
                "read_file",
                serde_json::json!({ "Path": format!("{repo_str}/README.md") }),
                None,
            ),
            // Unrecognised schema version must increment skipped_lines.
            serde_json::json!({
                "type": "toolCall",
                "schemaVersion": "99.0",
                "conversationId": "agy-sess-1",
                "timestamp": "2026-10-01T10:00:04Z",
                "toolCall": { "name": "write_file", "args": { "Path": format!("{repo_str}/src/future.rs") } }
            })
            .to_string(),
        ]
        .join("\n");
        let transcript_file = conv_dir.join("agy-sess-1.jsonl");
        std::fs::write(&transcript_file, format!("{lines}\n")).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set(ROOT_ENV, agy_root.path());

        let first = ingest_transcripts(repo_str);
        assert_eq!(first.recorded, 2, "{first:?}");
        assert_eq!(first.skipped_lines, 1, "{first:?}");
        assert_eq!(first.walk_complete, Some(true), "{first:?}");
        assert!(first.error.is_empty(), "{first:?}");

        let rows = ledger::tail(repo_str, 0, 50).unwrap();
        let agy_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.actor_id.as_deref() == Some("antigravity"))
            .collect();
        assert_eq!(agy_rows.len(), 2, "{agy_rows:?}");
        assert!(agy_rows
            .iter()
            .any(|r| r.object.as_deref() == Some(&format!("{repo_str}/src/auth.rs"))));
        assert!(agy_rows
            .iter()
            .any(|r| r.object.as_deref() == Some("cargo test --lib")));

        // Idempotent second pass: zero new rows, zero duplicates.
        let second = ingest_transcripts(repo_str);
        assert_eq!(second.recorded, 0, "{second:?}");
        assert_eq!(second.duplicates_refused, 0, "{second:?}");

        // Appending a new call resumes from byte offset and recovers meta context.
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript_file)
            .unwrap();
        writeln!(
            f,
            "{}",
            agy_tool_call(
                "agy-sess-1",
                "2026-10-01T10:00:05Z",
                "edit_file",
                serde_json::json!({ "TargetFile": "src/lib.rs" }),
                None,
            )
        )
        .unwrap();
        drop(f);

        let third = ingest_transcripts(repo_str);
        assert_eq!(third.recorded, 1, "{third:?}");
        let rows_after = ledger::tail(repo_str, 0, 50).unwrap();
        assert!(rows_after.iter().any(|r| {
            r.actor_id.as_deref() == Some("antigravity")
                && r.object.as_deref() == Some(&format!("{repo_str}/src/lib.rs"))
        }));
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_refuses_symlinks_outside_root() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let agy_root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_str().unwrap();

        let escaped = outside.path().join("escaped.jsonl");
        std::fs::write(
            &escaped,
            format!(
                "{}\n{}\n",
                agy_meta("agy-esc", repo_str),
                agy_tool_call(
                    "agy-esc",
                    "2026-10-01T10:00:01Z",
                    "write_file",
                    serde_json::json!({ "Path": format!("{repo_str}/src/escaped.rs") }),
                    Some(repo_str),
                )
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&escaped, agy_root.path().join("link.jsonl")).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set(ROOT_ENV, agy_root.path());

        let out = ingest_transcripts(repo_str);
        assert_eq!(out.recorded, 0, "{out:?}");
        assert_eq!(out.refused_outside_corpus, 1, "{out:?}");
    }
}
