// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a transcript line shows of the inputs a step ran on, and why a tool call
//! failed.
//!
//! The text of a prompt, a memory file, a tool schema or a system prompt is read
//! here to digest it and is dropped with the line. What leaves the parser is a
//! [`ContentHash`]: a plain hash, which could be tried against guesses of a short
//! prompt, so it is never stored, logged or saved with a cursor. [`input_set`]
//! turns it into the keyed digest that a row holds. The text of an error is read
//! for the kind of failure it names and is dropped the same way.
//!
//! Every function here looks at one line and nothing before it.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::trace::digest::TraceKey;
use crate::trace::inputs::{InputKind, InputSet};
use crate::trace::links::{Link, LinkKind};

/// What a line showed that is not a call.
#[derive(Debug, Clone, PartialEq)]
pub enum TraceRow {
    /// Inputs of the steps that follow the line.
    Inputs {
        /// The host's id of the line.
        line_id: String,
        /// Which kind of line it was: `prompt`, or the attachment's type. Two
        /// digests of one input can be compared only when this is the same.
        shown_by: &'static str,
        inputs: Vec<(InputKind, Observed)>,
    },
    /// A tool result flagged as an error.
    Failed(ErrorClass),
    /// A turn that ended because the host's request to the model failed.
    TurnFailed {
        /// The host's id of the line.
        line_id: String,
        class: ErrorClass,
    },
}

/// The value of one input as the parser carries it.
#[derive(Debug, Clone, PartialEq)]
pub enum Observed {
    Hash(ContentHash),
    Plain(String),
}

/// An unkeyed SHA-256 of an input. Its `Debug` does not print it.
#[derive(Clone, PartialEq)]
pub struct ContentHash([u8; 32]);

impl std::fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ContentHash")
    }
}

/// The inputs a row records. Without a key the digested kinds stay missing.
#[must_use]
pub(super) fn input_set(inputs: &[(InputKind, Observed)], key: Option<&TraceKey>) -> InputSet {
    let mut set = InputSet::default();
    for (kind, observed) in inputs {
        match (observed, key) {
            (Observed::Plain(value), _) => set.plain(*kind, value),
            (Observed::Hash(hash), Some(key)) => set.digest(key, *kind, &[&hash.0]),
            (Observed::Hash(_), None) => {}
        }
    }
    set
}

/// The inputs that a line showed and that could not be digested for want of a key:
/// what an earlier line showed of them may not hold any more.
pub(super) fn unread(
    inputs: &[(InputKind, Observed)],
    key: Option<&TraceKey>,
) -> Vec<&'static str> {
    inputs
        .iter()
        .filter(|(_, observed)| key.is_none() && matches!(observed, Observed::Hash(_)))
        .map(|(kind, _)| kind.as_str())
        .collect()
}

/// A host's id, when it has the form of one.
pub(super) fn id_text(text: &str) -> Option<String> {
    Link::new(LinkKind::Prompt, text).map(|link| link.id)
}

/// A digest of ids a row holds in the clear, for its identity.
pub(super) fn ids_digest(ids: &[&str]) -> u64 {
    crate::ledger::ids::fnv1a64(ids.join("\0").as_bytes())
}

/// A hash over parts, each with its length, so parts split differently differ.
#[derive(Default)]
struct Parts(Sha256);

impl Parts {
    fn text(&mut self, text: &str) {
        self.0.update((text.len() as u64).to_be_bytes());
        self.0.update(text.as_bytes());
    }

    /// `value` with its object keys in order, so the order they were written in
    /// does not matter.
    fn json(&mut self, value: &Value) {
        match value {
            Value::Object(object) => {
                let mut members: Vec<_> = object.iter().collect();
                members.sort_by_key(|(name, _)| *name);
                self.0.update(b"{");
                self.0.update((members.len() as u64).to_be_bytes());
                for (name, member) in members {
                    self.text(name);
                    self.json(member);
                }
            }
            Value::Array(items) => {
                self.0.update(b"[");
                self.0.update((items.len() as u64).to_be_bytes());
                for item in items {
                    self.json(item);
                }
            }
            Value::String(text) => {
                self.0.update(b"\"");
                self.text(text);
            }
            other => {
                self.0.update(b"=");
                self.text(&other.to_string());
            }
        }
    }

    fn finish(self) -> Observed {
        Observed::Hash(ContentHash(self.0.finalize().into()))
    }
}

/// The tags of the lines that can show an input, as Claude Code writes them.
const USER_TAG: &str = "\"type\":\"user\"";
const ATTACHMENT_TAG: &str = "\"type\":\"attachment\"";

/// The attachments that are read. Every other one (reminders, listings of names,
/// hook output) is skipped unparsed.
const ATTACHMENTS: [&str; 6] = [
    "\"type\":\"instructions\"",
    "\"type\":\"cowork_memory_context\"",
    "\"type\":\"deferred_tools_record\"",
    "\"type\":\"prompt_snapshot\"",
    "\"type\":\"model\"",
    "\"type\":\"queued_command\"",
];

/// Whether `line` is worth parsing for inputs. Text searches only: most lines
/// answer no.
pub(super) fn may_show_input(line: &str) -> bool {
    line.contains(USER_TAG)
        || (line.contains(ATTACHMENT_TAG) && ATTACHMENTS.iter().any(|tag| line.contains(tag)))
}

/// A line of a kind that shows an input, in a shape this build does not know.
/// It is counted as unreadable: part of an input must not pass for all of it.
#[derive(Debug, PartialEq)]
pub(super) struct UnknownShape;

/// What [`inputs_of`] found on a line.
#[derive(Debug, PartialEq)]
pub(super) struct Shown {
    pub by: &'static str,
    pub inputs: Vec<(InputKind, Observed)>,
}

/// The inputs `record`, a user or attachment record, shows. `None` for one that
/// shows none.
pub(super) fn inputs_of(record: &Value) -> Result<Option<Shown>, UnknownShape> {
    if record["type"] == "user" {
        return prompt_line(record);
    }
    let attachment = &record["attachment"];
    let cwd = record["cwd"].as_str().unwrap_or_default();
    let (by, kind, observed) = match attachment["type"].as_str() {
        Some("instructions") => (
            "instructions",
            InputKind::Memory,
            instructions(attachment, cwd)?,
        ),
        Some("cowork_memory_context") => {
            let mut parts = Parts::default();
            parts.text(attachment["content"].as_str().ok_or(UnknownShape)?);
            ("cowork_memory_context", InputKind::Memory, parts.finish())
        }
        Some("deferred_tools_record") => (
            "deferred_tools_record",
            InputKind::ToolSchema,
            tool_record(attachment)?,
        ),
        Some("prompt_snapshot") => (
            "prompt_snapshot",
            InputKind::SystemPrompt,
            system_prompt(attachment)?,
        ),
        Some("model") => {
            let identity = &attachment["identity"];
            let model = identity["modelId"]
                .as_str()
                .or_else(|| identity.as_str())
                .ok_or(UnknownShape)?;
            ("model", InputKind::Model, Observed::Plain(model.into()))
        }
        // A prompt typed while the agent was working.
        Some("queued_command") => {
            let typed = matches!(attachment["commandMode"].as_str(), None | Some("prompt"));
            if !typed || !from_a_person(attachment) {
                return Ok(None);
            }
            let Some(prompt) = prompt(&attachment["prompt"])? else {
                return Ok(None);
            };
            ("prompt", InputKind::Prompt, prompt)
        }
        _ => return Ok(None),
    };
    Ok(Some(Shown {
        by,
        inputs: vec![(kind, observed)],
    }))
}

/// Whether nothing says that the host wrote the line itself (a notice that a
/// background task ended, say).
fn from_a_person(record: &Value) -> bool {
    record["isMeta"] != true && matches!(record["origin"]["kind"].as_str(), None | Some("human"))
}

fn prompt_line(record: &Value) -> Result<Option<Shown>, UnknownShape> {
    // The summary that replaces a long conversation is not what was asked.
    if !from_a_person(record) || record["isCompactSummary"] == true {
        return Ok(None);
    }
    let Some(prompt) = prompt(&record["message"]["content"])? else {
        return Ok(None);
    };
    let mut inputs = vec![(InputKind::Prompt, prompt)];
    if let Some(mode) = record["permissionMode"].as_str() {
        inputs.push((InputKind::PermissionMode, Observed::Plain(mode.into())));
    }
    Ok(Some(Shown {
        by: "prompt",
        inputs,
    }))
}

/// A message's content as one prompt: text, or a list of blocks. An image or any
/// other block counts too, since the same words beside another picture are
/// another prompt.
fn prompt(content: &Value) -> Result<Option<Observed>, UnknownShape> {
    let mut parts = Parts::default();
    match content {
        Value::String(text) if text.is_empty() => return Ok(None),
        Value::String(text) => {
            parts.text("text");
            parts.text(text);
        }
        Value::Array(blocks) => {
            if blocks.is_empty() || blocks.iter().any(|b| b["type"] == "tool_result") {
                return Ok(None);
            }
            for block in blocks {
                match (block["type"].as_str(), block["text"].as_str()) {
                    (Some("text"), Some(text)) => {
                        parts.text("text");
                        parts.text(text);
                    }
                    _ => {
                        parts.text("block");
                        parts.json(block);
                    }
                }
            }
        }
        _ => return Err(UnknownShape),
    }
    Ok(Some(parts.finish()))
}

fn instructions(attachment: &Value, cwd: &str) -> Result<Observed, UnknownShape> {
    let mut parts = Parts::default();
    for file in attachment["files"].as_array().ok_or(UnknownShape)? {
        let (Some(path), Some(content)) = (file["path"].as_str(), file["content"].as_str()) else {
            return Err(UnknownShape);
        };
        parts.text(&relative_name(path, cwd));
        parts.text(content);
    }
    Ok(parts.finish())
}

/// `path` below `cwd`, or its last component when it is elsewhere, so one file
/// has one name in every worktree and for every user.
fn relative_name(path: &str, cwd: &str) -> String {
    let (path, cwd) = (path.replace('\\', "/"), cwd.replace('\\', "/"));
    let cwd = cwd.trim_end_matches('/');
    let below = (!cwd.is_empty())
        .then(|| path.strip_prefix(cwd)?.strip_prefix('/'))
        .flatten();
    below
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default())
        .to_string()
}

fn tool_record(attachment: &Value) -> Result<Observed, UnknownShape> {
    let entries = attachment["entries"].as_array().ok_or(UnknownShape)?;
    let mut tools = Vec::with_capacity(entries.len());
    for entry in entries {
        let (Some(name), true) = (entry["name"].as_str(), entry["input_schema"].is_object()) else {
            return Err(UnknownShape);
        };
        tools.push((name, &entry["description"], &entry["input_schema"]));
    }
    tools.sort_by_key(|(name, ..)| *name);
    let mut parts = Parts::default();
    for (name, description, schema) in tools {
        parts.text(name);
        parts.json(description);
        parts.json(schema);
    }
    Ok(parts.finish())
}

fn system_prompt(attachment: &Value) -> Result<Observed, UnknownShape> {
    let mut parts = Parts::default();
    match &attachment["systemPrompt"] {
        Value::String(text) => parts.text(text),
        Value::Array(blocks) => {
            for block in blocks {
                parts.text(block.as_str().ok_or(UnknownShape)?);
            }
        }
        _ => return Err(UnknownShape),
    }
    Ok(parts.finish())
}

/// Why a tool call failed, as far as the host's message says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    SchemaValidation,
    UnknownTool,
    PermissionDenied,
    Timeout,
    NotFound,
    RateLimited,
    ContextLimit,
    CommandFailed,
    Other,
}

impl ErrorClass {
    /// The word `detail_json.error_class` carries.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SchemaValidation => "schema_validation",
            Self::UnknownTool => "unknown_tool",
            Self::PermissionDenied => "permission_denied",
            Self::Timeout => "timeout",
            Self::NotFound => "not_found",
            Self::RateLimited => "rate_limited",
            Self::ContextLimit => "context_limit",
            Self::CommandFailed => "command_failed",
            Self::Other => "other",
        }
    }
}

/// The kind of failure that ended a turn, from the host's own word for it and the
/// HTTP status. Of the words only `rate_limit` has been seen in a transcript; the
/// rest goes by the status. It is never a context limit, which is said of a tool's
/// result.
pub(super) fn turn_error_class(error: &str, status: Option<u64>) -> ErrorClass {
    match (error, status) {
        ("rate_limit" | "overloaded", _) | (_, Some(429 | 529)) => ErrorClass::RateLimited,
        (_, Some(408 | 504)) => ErrorClass::Timeout,
        _ => ErrorClass::Other,
    }
}

/// How much of an error's text is read. A host's own message comes first.
pub(super) const ERROR_HEAD_BYTES: usize = 2048;

/// The first `max` bytes of `text`, cut at a character.
pub(super) fn head_of(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What each kind of failure says, lowercase. At one place in a text the first
/// listed wins.
const ERROR_WORDS: [(ErrorClass, &[&str]); 8] = [
    (
        ErrorClass::UnknownTool,
        &[
            "no such tool available",
            "unknown tool",
            "tool not found",
            "mcp error -32601",
            "mcp error -32602: tool ",
        ],
    ),
    (
        ErrorClass::SchemaValidation,
        &[
            "inputvalidationerror",
            "input validation error",
            "invalid arguments for tool",
            "could not be parsed as json",
            "mcp error -32602",
        ],
    ),
    (
        ErrorClass::PermissionDenied,
        &[
            "permission to use",
            "permissions to",
            "permission denied",
            "permission for this",
            "doesn't want to proceed with this tool use",
            "doesn't want to take this action",
            "pretooluse:",
            "blocked by hook",
            "requires approval",
            "operation not permitted",
            "access denied",
            "eacces",
        ],
    ),
    (
        ErrorClass::ContextLimit,
        &[
            "exceeds maximum allowed tokens",
            "exceeds maximum allowed size",
            "prompt is too long",
            "maximum context length",
            "context window",
        ],
    ),
    (
        ErrorClass::RateLimited,
        &[
            "rate limit",
            "rate_limit",
            "rate-limit",
            "too many requests",
            "status code 429",
            "quota exceeded",
        ],
    ),
    (
        ErrorClass::Timeout,
        &["timed out", "etimedout", "deadline exceeded"],
    ),
    (
        ErrorClass::NotFound,
        &[
            "does not exist",
            "no such file or directory",
            "enoent",
            "not found",
            "status code 404",
        ],
    ),
    (
        ErrorClass::CommandFailed,
        &["command failed", "exited with code", "non-zero exit"],
    ),
];

/// The kind of failure an error's text names. The words that come first decide:
/// a message opens with what went wrong and may quote anything after it.
#[must_use]
pub fn classify_error(text: &str) -> ErrorClass {
    let text = head_of(text, ERROR_HEAD_BYTES).to_ascii_lowercase();
    let text = text.trim_start();
    let text = text.strip_prefix("<tool_use_error>").unwrap_or(text);
    let text = text.strip_prefix("error: ").unwrap_or(text);
    // What follows an exit code is the command's own output, which can say
    // anything, but for the host's line when it stopped the command itself.
    if let Some(rest) = text.strip_prefix("exit code ") {
        let next = rest.lines().nth(1).unwrap_or_default();
        return if next.trim_start().starts_with("command timed out") {
            ErrorClass::Timeout
        } else {
            ErrorClass::CommandFailed
        };
    }
    ERROR_WORDS
        .iter()
        .filter_map(|(class, words)| {
            let at = words.iter().filter_map(|word| text.find(word)).min()?;
            Some((at, *class))
        })
        .min_by_key(|(at, _)| *at)
        .map_or(ErrorClass::Other, |(_, class)| class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(content: Value) -> Value {
        json!({ "type": "user", "message": { "role": "user", "content": content } })
    }

    fn attachment(attachment: Value) -> Value {
        json!({ "type": "attachment", "cwd": "/repo", "attachment": attachment })
    }

    /// The one input `record` shows.
    fn seen(record: &Value) -> (InputKind, Observed) {
        let mut shown = inputs_of(record).unwrap().unwrap();
        assert_eq!(shown.inputs.len(), 1, "{shown:?}");
        shown.inputs.remove(0)
    }

    #[test]
    fn an_error_is_named_by_what_the_host_said_first() {
        use ErrorClass as E;
        for (text, class) in [
            ("<tool_use_error>InputValidationError: Bash failed due to the following issue:\nThe required parameter `command` is missing</tool_use_error>", E::SchemaValidation),
            ("MCP error -32602: Input validation error: Invalid arguments for tool search", E::SchemaValidation),
            ("<tool_use_error>Error: No such tool available: Frobnicate</tool_use_error>", E::UnknownTool),
            ("MCP error -32602: Tool frobnicate not found", E::UnknownTool),
            ("Claude requested permissions to use Bash, but you haven't granted it yet.", E::PermissionDenied),
            ("Permission to use Bash with command rm -rf x has been denied.", E::PermissionDenied),
            ("The user doesn't want to proceed with this tool use. The tool use was rejected", E::PermissionDenied),
            ("PreToolUse:Edit hook error: [guard]: another worktree holds this file", E::PermissionDenied),
            ("EACCES: permission denied, open '/etc/shadow'", E::PermissionDenied),
            ("MCP error -32001: Request timed out", E::Timeout),
            ("Exit code 143\nCommand timed out after 2m 0s\npartial", E::Timeout),
            ("File does not exist. Current working directory: /repo", E::NotFound),
            ("ENOENT: no such file or directory, stat '/repo/x'", E::NotFound),
            ("<tool_use_error>String to replace not found in file.\nString: a</tool_use_error>", E::NotFound),
            ("API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}", E::RateLimited),
            ("Too Many Requests", E::RateLimited),
            ("File content (31000 tokens) exceeds maximum allowed tokens (25000). Use offset", E::ContextLimit),
            ("Exit code 2\nerror: unrecognized argument", E::CommandFailed),
            ("File has not been read yet. Read it first before writing to it.", E::Other),
            ("", E::Other),
        ] {
            assert_eq!(classify_error(text), class, "{text}");
        }
    }

    #[test]
    fn a_failed_turn_is_named_by_the_hosts_word_or_the_status() {
        use ErrorClass as E;
        for (error, status, class) in [
            ("rate_limit", Some(429), E::RateLimited),
            ("rate_limit", None, E::RateLimited),
            ("", Some(529), E::RateLimited),
            ("", Some(504), E::Timeout),
            ("prompt is too long", Some(400), E::Other),
            ("", None, E::Other),
        ] {
            assert_eq!(turn_error_class(error, status), class, "{error} {status:?}");
        }
    }

    #[test]
    fn what_a_command_printed_or_a_message_quoted_does_not_name_the_failure() {
        for output in [
            "Exit code 1\nInputValidationError: No such tool available",
            "Exit code 1\nfoo\nCommand timed out after 2m",
        ] {
            assert_eq!(classify_error(output), ErrorClass::CommandFailed);
        }
        let quoted =
            "Permission to use Bash with command grep 'unknown tool: timed out' has been denied.";
        assert_eq!(classify_error(quoted), ErrorClass::PermissionDenied);
        // Past the head nothing is read, and a cut inside a character is safe.
        let late = format!("{}timed out", "é".repeat(ERROR_HEAD_BYTES));
        assert_eq!(classify_error(&late), ErrorClass::Other);
        assert_eq!(head_of("éé", 3), "é");
    }

    #[test]
    fn a_prompt_is_one_digest_however_it_is_written_and_every_block_counts() {
        let plain = seen(&user(json!("do it")));
        assert_eq!(plain.0, InputKind::Prompt);
        assert_eq!(
            plain,
            seen(&user(json!([{ "type": "text", "text": "do it" }])))
        );
        assert_ne!(plain, seen(&user(json!("do it."))));
        let picture = |data: &str| {
            seen(&user(json!([
                { "type": "text", "text": "do it" },
                { "type": "image", "source": { "data": data } }
            ])))
        };
        assert_ne!(picture("a"), picture("b"), "another picture, same words");
        assert_ne!(picture("a"), plain);
        let split = json!([{ "type": "text", "text": "do" }, { "type": "text", "text": " it" }]);
        assert_ne!(plain, seen(&user(split)));
    }

    #[test]
    fn what_a_person_did_not_ask_is_not_a_prompt() {
        let mut meta = user(json!("x"));
        meta["isMeta"] = json!(true);
        let mut summary = user(json!("x"));
        summary["isCompactSummary"] = json!(true);
        let mut notice = user(json!("x"));
        notice["origin"] = json!({ "kind": "task-notification" });
        let result = user(json!([{ "type": "tool_result", "content": "x" }]));
        let queued = attachment(
            json!({ "type": "queued_command", "prompt": "x", "commandMode": "task-notification" }),
        );
        for record in [meta, summary, notice, result, queued, user(json!(""))] {
            assert_eq!(inputs_of(&record), Ok(None), "{record}");
        }
        let typed = json!({ "type": "queued_command", "prompt": "do it", "commandMode": "prompt" });
        assert_eq!(seen(&attachment(typed)), seen(&user(json!("do it"))));
    }

    #[test]
    fn a_memory_file_has_one_name_in_every_worktree() {
        let files = |cwd: &str, path: &str, content: &str| {
            let mut record = attachment(json!({
                "type": "instructions",
                "files": [{ "path": path, "type": "Project", "content": content }]
            }));
            record["cwd"] = json!(cwd);
            seen(&record)
        };
        let one = files("/repo", "/repo/docs/CLAUDE.md", "rule");
        assert_eq!(one.0, InputKind::Memory);
        assert_eq!(one, files("/wt/a/", "/wt/a/docs/CLAUDE.md", "rule"));
        assert_eq!(one, files("C:\\repo", "C:\\repo\\docs\\CLAUDE.md", "rule"));
        assert_ne!(one, files("/repo", "/repo/docs/CLAUDE.md", "rule 2"));
        assert_ne!(one, files("/repo", "/repo/CLAUDE.md", "rule"));
        assert_eq!(
            relative_name("/home/a/.claude/CLAUDE.md", "/repo"),
            "CLAUDE.md"
        );
        assert_eq!(relative_name("/repo-other/x/A.md", "/repo"), "A.md");
    }

    #[test]
    fn a_tool_record_is_the_same_in_any_order_and_changes_with_a_schema() {
        let record = |text: &str| seen(&attachment(serde_json::from_str(text).unwrap()));
        let one = record(
            r#"{"type":"deferred_tools_record","entries":[
                {"name":"a","description":"A","input_schema":{"type":"object","required":["x"]}},
                {"name":"b","description":"B","input_schema":{}}]}"#,
        );
        assert_eq!(one.0, InputKind::ToolSchema);
        assert_eq!(
            one,
            record(
                r#"{"type":"deferred_tools_record","entries":[
                {"input_schema":{},"description":"B","name":"b"},
                {"name":"a","input_schema":{"required":["x"],"type":"object"},"description":"A"}]}"#,
            )
        );
        assert_ne!(
            one,
            record(
                r#"{"type":"deferred_tools_record","entries":[
                {"name":"a","description":"A","input_schema":{"type":"object","required":["y"]}},
                {"name":"b","description":"B","input_schema":{}}]}"#,
            )
        );
    }

    #[test]
    fn an_attachment_of_another_shape_is_unreadable_and_never_partly_digested() {
        for malformed in [
            json!({ "type": "instructions" }),
            json!({ "type": "instructions", "files": "x" }),
            json!({ "type": "instructions", "files": [{ "path": "/a", "content": "x" }, { "path": 3 }] }),
            json!({ "type": "cowork_memory_context", "content": ["x"] }),
            json!({ "type": "deferred_tools_record", "entries": { "a": 1 } }),
            json!({ "type": "deferred_tools_record", "entries": [{ "name": "a" }] }),
            json!({ "type": "prompt_snapshot", "systemPrompt": [1] }),
            json!({ "type": "prompt_snapshot" }),
            json!({ "type": "model", "identity": 4 }),
            json!({ "type": "queued_command", "prompt": 4 }),
        ] {
            let record = attachment(malformed);
            assert_eq!(inputs_of(&record), Err(UnknownShape), "{record}");
        }
        for other in [json!("x"), json!(null), json!({ "type": "date" })] {
            assert_eq!(inputs_of(&attachment(other)), Ok(None));
        }
        assert_eq!(inputs_of(&user(json!(7))), Err(UnknownShape));
    }

    #[test]
    fn without_a_key_a_digested_input_is_missing_and_a_plain_one_is_kept() {
        let mut record = user(json!("do it"));
        record["permissionMode"] = json!("plan");
        let shown = inputs_of(&record).unwrap().unwrap();
        let bare = input_set(&shown.inputs, None);
        assert_eq!(bare.get(InputKind::Prompt), None);
        assert!(bare.missing().contains(&InputKind::Prompt));
        assert_eq!(bare.get(InputKind::PermissionMode), Some("plan"));
        let keyed = input_set(&shown.inputs, Some(&TraceKey::fixed(1)));
        assert!(keyed.get(InputKind::Prompt).is_some());
        // The plain hash is not what is recorded, and does not print.
        let Observed::Hash(hash) = &shown.inputs[0].1 else {
            panic!("a prompt is hashed");
        };
        let plain = crate::engine::campaign_formal::hex_sha256(&hash.0);
        assert!(!keyed.to_json().to_string().contains(&plain));
        assert_eq!(format!("{hash:?}"), "ContentHash");
    }
}
