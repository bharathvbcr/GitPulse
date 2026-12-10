//! A conversation's earlier turns, read from Claude Code's own transcript.
//!
//! When Mavi resumes a conversation (after a quit, after "Bring back to Mavi",
//! or taking one over from a terminal tab) the agent process remembers
//! everything and the page remembers nothing. The transcript Claude Code keeps
//! at `<config>/projects/<encoded cwd>/<session>.jsonl` is the record; this
//! module turns it into the same lines the timeline is built from, so earlier
//! turns render exactly as live ones do (tool rows, edits with their hunks,
//! thinking, interruptions), and seeds them into the session's replay ring.
//!
//! The transcript is a superset of the stream-json wire. Kept: the person's
//! prompts (`user` with text content, as `mavi_user`), assistant blocks
//! (`assistant`, as is), tool results (`user` with `tool_result` blocks; the
//! `toolUseResult` field becomes the wire's `tool_use_result`), interruption
//! markers, and compaction boundaries. Dropped: subagent side-chains,
//! attachments, queue and cost bookkeeping, meta and local-command entries.
//! Turn ends are not recorded in a transcript; a synthetic `result` closes
//! each turn before the next prompt (marked `mavi_history`, with no cost or
//! duration, which the transcript does not say per turn).
//!
//! Every produced line goes through [`super::wire::prepare`], so a history
//! line is slimmed and redacted exactly as a live one is. Bounded: the last
//! [`MAX_READ_BYTES`] of the file and the last [`MAX_LINES`] produced lines;
//! a cut is announced in the opening marker.

use super::wire;
use crate::workbench::conversation::{
    claude_config_dirs, claude_project_dir_name, locate_claude_transcript_in,
    ClaudeTranscriptLocation,
};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The most of a transcript read: its tail, where the recent turns are.
pub(crate) const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
/// The most timeline lines a history seeds.
pub(crate) const MAX_LINES: usize = 4_000;

/// Earlier turns, ready for the ring.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub lines: Vec<String>,
    /// Prompts seen, so the next turn continues the numbering.
    pub turns: u32,
    /// The conversation being resumed, when this is a resume.
    pub resumed: Option<String>,
}

/// Where a conversation's transcript is, relative to a checkout.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaviTranscriptState {
    /// Saved for this checkout: resuming here finds it.
    Found,
    /// Saved for another directory: Claude Code resumes it only there.
    Elsewhere,
    Absent,
    Unknown,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MaviConversationCheck {
    pub state: MaviTranscriptState,
    pub reason: Option<String>,
    /// The worktree root the conversation would resume in, canonical, so the
    /// page can tell whether a Mavi thread already works there.
    pub root: Option<String>,
}

/// Where `conversation`'s transcript is, for a resume in `root`.
pub(crate) fn check(root: &Path, conversation: &str) -> MaviConversationCheck {
    match locate_claude_transcript_in(&claude_config_dirs(), conversation, Some(root)) {
        ClaudeTranscriptLocation::Found { in_checkout_project: true, .. } => MaviConversationCheck {
            state: MaviTranscriptState::Found,
            reason: None,
            root: Some(root.to_string_lossy().into_owned()),
        },
        ClaudeTranscriptLocation::Found { .. } => MaviConversationCheck {
            state: MaviTranscriptState::Elsewhere,
            reason: Some(
                "Claude Code saved this conversation for another directory; it can only continue there.".into(),
            ),
            root: None,
        },
        ClaudeTranscriptLocation::Absent => MaviConversationCheck {
            state: MaviTranscriptState::Absent,
            reason: Some("Claude Code saved no conversation with this id.".into()),
            root: None,
        },
        ClaudeTranscriptLocation::Unknown(why) => MaviConversationCheck {
            state: MaviTranscriptState::Unknown,
            reason: Some(format!("Couldn't look for the conversation: {why}")),
            root: None,
        },
    }
}

/// Reads and converts the transcript of `conversation` saved for `root`.
pub(crate) fn load(root: &Path, conversation: &str) -> Result<History, String> {
    let path = match locate_claude_transcript_in(&claude_config_dirs(), conversation, Some(root)) {
        ClaudeTranscriptLocation::Found {
            path,
            in_checkout_project: true,
        } => path,
        ClaudeTranscriptLocation::Found { .. } => {
            return Err("Claude Code saved this conversation for another directory.".into())
        }
        ClaudeTranscriptLocation::Absent => {
            return Err("Claude Code saved no conversation with this id.".into())
        }
        ClaudeTranscriptLocation::Unknown(why) => {
            return Err(format!("Couldn't look for the transcript: {why}"))
        }
    };
    let (text, cut) = read_tail(&path, MAX_READ_BYTES)
        .map_err(|e| format!("Couldn't read the transcript: {e}"))?;
    Ok(convert(&text, cut))
}

/// Directory holding Mavi's local NDJSON transcript journals for non-Claude
/// (Codex and ACP) threads, strictly on local disk under Waylode's config dir.
pub(crate) fn journal_dir() -> Result<PathBuf, String> {
    crate::tool_config::default_config_dir()
        .map(|d| d.join("mavi").join("journals"))
        .ok_or_else(|| "Couldn't locate Waylode's local config directory.".into())
}

/// Validates a thread key used to name a local NDJSON journal file.
/// Prevents path traversal and non-ASCII filename edge cases.
pub(crate) fn valid_journal_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn journal_path_in(dir: &Path, thread_key: &str) -> Result<PathBuf, String> {
    if !valid_journal_key(thread_key) {
        return Err("Invalid thread key for local transcript journal.".into());
    }
    Ok(dir.join(format!("{thread_key}.ndjson")))
}

fn should_persist_journal_line(value: &Value) -> bool {
    match value.get("type").and_then(Value::as_str) {
        Some("mavi_exit" | "mavi_history" | "mavi_history_end" | "mavi_stderr") => false,
        Some("system") if value.get("subtype").and_then(Value::as_str) == Some("init") => false,
        _ => true,
    }
}

/// Appends one redacted, slimmed NDJSON line to `dir/<thread_key>.ndjson`.
/// Drops live-only deltas (`!keep`) and session-lifecycle markers, and trims
/// the journal file if it grows past `max_bytes`.
pub(crate) fn append_journal_line_in_bounded(
    dir: &Path,
    thread_key: &str,
    raw_line: &str,
    max_bytes: u64,
) -> Result<(), String> {
    let path = journal_path_in(dir, thread_key)?;
    let prep = wire::prepare(raw_line.to_owned());
    if !prep.keep {
        return Ok(());
    }
    if let Some(val) = prep.value.as_ref() {
        if !should_persist_journal_line(val) {
            return Ok(());
        }
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Couldn't create Mavi journal directory: {e}"))?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Couldn't open Mavi journal: {e}"))?;
    writeln!(file, "{}", prep.text).map_err(|e| format!("Couldn't write Mavi journal: {e}"))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        drop(file);
        if let Ok((tail, _)) = read_tail(&path, max_bytes) {
            let _ = std::fs::write(&path, tail);
        }
    }
    Ok(())
}

/// Appends one redacted, slimmed NDJSON line to `dir/<thread_key>.ndjson`
/// bounded by [`MAX_READ_BYTES`].
pub(crate) fn append_journal_line_in(
    dir: &Path,
    thread_key: &str,
    raw_line: &str,
) -> Result<(), String> {
    append_journal_line_in_bounded(dir, thread_key, raw_line, MAX_READ_BYTES)
}

/// Appends one line to Waylode's default local journal directory.
pub(crate) fn append_journal_line(thread_key: &str, raw_line: &str) -> Result<(), String> {
    let dir = journal_dir()?;
    append_journal_line_in(&dir, thread_key, raw_line)
}

/// Loads bounded prior turns from `dir/<thread_key>.ndjson` for replay on resume.
pub(crate) fn load_journal_in(dir: &Path, thread_key: &str) -> Result<History, String> {
    load_journal_in_bounded(dir, thread_key, MAX_READ_BYTES, MAX_LINES)
}

pub(crate) fn load_journal_in_bounded(
    dir: &Path,
    thread_key: &str,
    max_bytes: u64,
    max_lines: usize,
) -> Result<History, String> {
    let path = journal_path_in(dir, thread_key)?;
    if !path.exists() {
        return Err("No local transcript journal exists for this thread yet.".into());
    }
    let (text, cut) =
        read_tail(&path, max_bytes).map_err(|e| format!("Couldn't read Mavi journal: {e}"))?;
    let mut out: Vec<String> = Vec::new();
    let mut turns: u32 = 0;

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(mut val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if !should_persist_journal_line(&val) {
            continue;
        }
        match val.get("type").and_then(Value::as_str) {
            Some("mavi_user") => {
                turns += 1;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("history".into(), json!(true));
                    obj.insert("turn".into(), json!(turns));
                }
            }
            Some("mavi_event")
                if val.get("kind").and_then(Value::as_str) == Some("turn_end") =>
            {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("history".into(), json!(true));
                }
            }
            Some("result") => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("mavi_history".into(), json!(true));
                }
            }
            _ => {}
        }
        let prep = wire::prepare(val.to_string());
        if prep.keep {
            out.push(prep.text);
        }
    }

    let mut truncated = cut;
    if out.len() > max_lines {
        out.drain(..out.len() - max_lines);
        truncated = true;
    }

    let mut lines = Vec::with_capacity(out.len() + 2);
    lines.push(wire::synthetic(
        "mavi_history",
        json!({"available": true, "turns": turns, "truncated": truncated, "source": "journal"}),
    ));
    lines.extend(out);
    lines.push(wire::synthetic("mavi_history_end", json!({"turns": turns})));
    Ok(History {
        lines,
        turns,
        resumed: None,
    })
}

/// Loads prior turns from Waylode's default local journal directory.
pub(crate) fn load_journal(thread_key: &str) -> Result<History, String> {
    let dir = journal_dir()?;
    load_journal_in(&dir, thread_key)
}

/// The last `max` bytes of `path`, starting at a line boundary when cut.
fn read_tail(path: &Path, max: u64) -> std::io::Result<(String, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let cut = len > max;
    if cut {
        file.seek(SeekFrom::Start(len - max))?;
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok((tail_text(&bytes, cut), cut))
}

/// A transcript tail as text. When the read was cut, its first line is a
/// fragment of a longer one and is dropped.
fn tail_text(bytes: &[u8], cut: bool) -> String {
    let text = String::from_utf8_lossy(bytes);
    if cut {
        text.split_once('\n')
            .map(|(_, rest)| rest.to_owned())
            .unwrap_or_default()
    } else {
        text.into_owned()
    }
}

/// Where a conversation's transcript is on an SSH host.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemoteTranscript {
    /// Saved for this directory, at this path on the host.
    Found(String),
    /// Saved for another directory on the host.
    Elsewhere,
    Absent,
}

/// Picks `conversation`'s transcript from what
/// [`super::ssh::remote_transcript_find_script`] printed: the directory's
/// physical and logical paths, then candidate transcript paths. The project
/// directory is matched with the same encoding a local resume uses
/// ([`claude_project_dir_name`]), for either spelling of the directory, as
/// [`locate_claude_transcript_in`] does for the canonical and given ones.
pub(crate) fn pick_remote_transcript(
    listing: &str,
    conversation: &str,
) -> Result<RemoteTranscript, String> {
    let mut lines = listing.lines();
    let physical = lines
        .next()
        .filter(|l| l.starts_with('/'))
        .ok_or_else(|| "The host did not say where the directory is.".to_string())?;
    let logical = lines
        .next()
        .filter(|l| l.starts_with('/'))
        .unwrap_or(physical);
    let want = [
        claude_project_dir_name(Path::new(physical)),
        claude_project_dir_name(Path::new(logical)),
    ];
    let suffix = format!("/{conversation}.jsonl");
    let mut elsewhere = false;
    for line in lines {
        let Some(project_path) = line.strip_suffix(&suffix) else {
            continue;
        };
        let Some((projects, project)) = project_path.rsplit_once('/') else {
            continue;
        };
        if !line.starts_with('/') || !projects.ends_with("/projects") || project.is_empty() {
            continue;
        }
        if want.iter().any(|w| w == project) {
            return Ok(RemoteTranscript::Found(line.to_owned()));
        }
        elsewhere = true;
    }
    Ok(if elsewhere {
        RemoteTranscript::Elsewhere
    } else {
        RemoteTranscript::Absent
    })
}

/// Parses what [`super::ssh::remote_tail_script`] printed (the file's size on
/// one line, then its tail) as transcript text and whether it was cut.
pub(crate) fn parse_remote_tail(bytes: &[u8], max: u64) -> Result<(String, bool), String> {
    let newline = bytes
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| "The host's answer was incomplete.".to_string())?;
    let size: u64 = String::from_utf8_lossy(&bytes[..newline])
        .trim()
        .parse()
        .map_err(|_| "The host's answer was incomplete.".to_string())?;
    let cut = size > max;
    Ok((tail_text(&bytes[newline + 1..], cut), cut))
}

/// How a remote resume's earlier turns were found.
#[derive(Debug)]
pub(crate) enum RemoteLoad {
    Loaded(History),
    /// Claude Code saved the conversation for another directory on the host,
    /// where alone it resumes.
    Elsewhere,
}

/// How long each ssh read of a remote resume may take.
const REMOTE_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// Reads and converts the transcript of `conversation` saved for `dir` on
/// `host`: one ssh read to find it, one to read its tail (at most
/// [`MAX_READ_BYTES`], as a local read). An error is a reason to show; the
/// resume itself goes on.
pub(crate) fn load_remote(host: &str, dir: &str, conversation: &str) -> Result<RemoteLoad, String> {
    use super::ssh;
    if !ssh::is_uuid(conversation) {
        return Err("A conversation id is a UUID.".into());
    }
    let (ok, bytes, _) = ssh::run_remote(
        host,
        &ssh::in_sh(&ssh::remote_transcript_find_script(dir, conversation)),
        REMOTE_READ_DEADLINE,
        64 * 1024,
    )?;
    if !ok {
        return Err("Couldn't look for the transcript on the host.".into());
    }
    let path = match pick_remote_transcript(&String::from_utf8_lossy(&bytes), conversation)? {
        RemoteTranscript::Found(path) => path,
        RemoteTranscript::Elsewhere => return Ok(RemoteLoad::Elsewhere),
        RemoteTranscript::Absent => {
            return Err("Claude Code saved no conversation with this id on the host.".into())
        }
    };
    let (ok, bytes, over) = ssh::run_remote(
        host,
        &ssh::in_sh(&ssh::remote_tail_script(&path, MAX_READ_BYTES)),
        REMOTE_READ_DEADLINE,
        MAX_READ_BYTES as usize + 64,
    )?;
    if !ok || over {
        return Err("Couldn't read the transcript from the host.".into());
    }
    let (text, cut) = parse_remote_tail(&bytes, MAX_READ_BYTES)?;
    Ok(RemoteLoad::Loaded(convert(&text, cut)))
}

struct ExtractedPrompt {
    text: String,
    attachments: Vec<wire::MaviAttachmentInfo>,
}

fn image_ext_for_mime(mime: Option<&str>) -> &'static str {
    match mime {
        Some("image/png") => "png",
        Some("image/jpeg") => "jpg",
        Some("image/gif") => "gif",
        Some("image/webp") => "webp",
        _ => "img",
    }
}

/// Extracts prompt text and lightweight image attachment placeholders from a
/// `user` entry, or None when it is not a user prompt.
fn extract_prompt(entry: &Value) -> Option<ExtractedPrompt> {
    if entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        || entry.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = entry.pointer("/message/content")?;
    let mut attachments = Vec::new();
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            if blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            {
                return None;
            }
            let mut texts = Vec::new();
            let image_total = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("image"))
                .count();
            let mut image_index = 0usize;
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(Value::as_str) {
                            texts.push(t.to_owned());
                        }
                    }
                    Some("image") => {
                        image_index += 1;
                        let mime = block
                            .pointer("/source/media_type")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let ext = image_ext_for_mime(mime.as_deref());
                        let name = if image_total <= 1 {
                            format!("image.{ext}")
                        } else {
                            format!("image-{image_index}.{ext}")
                        };
                        attachments.push(wire::MaviAttachmentInfo {
                            path: None,
                            name,
                            kind: "image".into(),
                            mime_type: mime,
                            size_bytes: None,
                            preview_data_url: None,
                            warning: None,
                        });
                    }
                    _ => {}
                }
            }
            texts.join("\n")
        }
        _ => return None,
    };
    let trimmed = text.trim();
    // Slash-command plumbing and caveats Claude Code records, not words the
    // person typed to the agent.
    if trimmed.starts_with("<command-")
        || trimmed.starts_with("<local-command")
        || trimmed.starts_with("<bash-")
        || trimmed.starts_with("Caveat:")
        || trimmed.starts_with("[Request interrupted")
    {
        return None;
    }
    if trimmed.is_empty() && attachments.is_empty() {
        return None;
    }
    Some(ExtractedPrompt { text, attachments })
}

fn is_interruption(entry: &Value) -> bool {
    let text = match entry.pointer("/message/content") {
        Some(Value::String(text)) => text.as_str(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .find_map(|b| b.get("text").and_then(Value::as_str))
            .unwrap_or_default(),
        _ => "",
    };
    text.trim_start().starts_with("[Request interrupted")
}

fn timestamp_ms(entry: &Value) -> Option<u64> {
    crate::ledger::ids::parse_event_time(entry.get("timestamp")?.as_str()?)
}

/// Converts transcript text into timeline lines. Pure, so it is tested
/// against real transcript shapes.
pub(crate) fn convert(text: &str, cut: bool) -> History {
    let mut out: Vec<String> = Vec::new();
    let mut turns: u32 = 0;
    let mut open = false;
    let mut interrupted = false;
    let close = |out: &mut Vec<String>, interrupted: bool| {
        out.push(
            json!({
                "type": "result",
                "subtype": if interrupted { "error_during_execution" } else { "success" },
                "mavi_history": true,
            })
            .to_string(),
        );
    };
    for raw in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match entry.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(prompt) = extract_prompt(&entry) {
                    if open {
                        close(&mut out, interrupted);
                    }
                    turns += 1;
                    open = true;
                    interrupted = false;
                    // A turn Claude Code started itself (a background task
                    // reporting back) is recorded as a prompt with a system
                    // source; it is not the person's words.
                    let automatic = entry.get("promptSource").and_then(Value::as_str)
                        == Some("system")
                        || entry.get("origin").is_some_and(Value::is_object);
                    let mut line = if automatic {
                        json!({"type": "mavi_user", "text": "", "turn": turns, "history": true, "automatic": true})
                    } else {
                        let mut obj = json!({"type": "mavi_user", "text": prompt.text.trim_end(), "turn": turns, "history": true});
                        if !prompt.attachments.is_empty() {
                            obj["attachments"] = json!(prompt.attachments);
                        }
                        obj
                    };
                    if let Some(at) = timestamp_ms(&entry) {
                        line["at"] = json!(at);
                    }
                    out.push(line.to_string());
                } else if is_interruption(&entry) {
                    interrupted = true;
                    out.push(json!({"type": "user", "message": entry.get("message").cloned().unwrap_or(Value::Null)}).to_string());
                } else if entry
                    .pointer("/message/content")
                    .is_some_and(Value::is_array)
                {
                    let mut line = json!({"type": "user", "message": entry.get("message").cloned().unwrap_or(Value::Null)});
                    if let Some(result) = entry.get("toolUseResult").filter(|r| r.is_object()) {
                        line["tool_use_result"] = result.clone();
                    }
                    out.push(line.to_string());
                }
            }
            Some("assistant") => {
                if let Some(message) = entry.get("message").filter(|m| m.is_object()) {
                    out.push(json!({"type": "assistant", "message": message}).to_string());
                }
            }
            Some("system")
                if entry.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
            {
                out.push(json!({"type": "system", "subtype": "compact_boundary"}).to_string());
            }
            _ => {}
        }
    }
    if open {
        close(&mut out, interrupted);
    }
    let mut truncated = cut;
    if out.len() > MAX_LINES {
        out.drain(..out.len() - MAX_LINES);
        truncated = true;
    }
    let mut lines = Vec::with_capacity(out.len() + 2);
    lines.push(wire::synthetic(
        "mavi_history",
        json!({"available": true, "turns": turns, "truncated": truncated}),
    ));
    lines.extend(out.into_iter().map(|line| wire::prepare(line).text));
    lines.push(wire::synthetic("mavi_history_end", json!({"turns": turns})));
    History {
        lines,
        turns,
        resumed: None,
    }
}

/// The marker a resume seeds when no history could be read.
pub(crate) fn unavailable(reason: &str) -> History {
    History {
        lines: vec![wire::synthetic(
            "mavi_history",
            json!({"available": false, "reason": reason}),
        )],
        turns: 0,
        resumed: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entry shapes from a real Claude Code 2.1.330 transcript: a prompt, the
    /// bookkeeping around it, an edit with its result, a second prompt that
    /// was interrupted mid-answer.
    fn transcript() -> String {
        [
            json!({"type":"queue-operation","operation":"enqueue","content":"x"}),
            json!({"type":"user","isSidechain":false,"timestamp":"2026-11-23T06:33:40.000Z","message":{"role":"user","content":"Append world to a.txt"}}),
            json!({"type":"attachment","isSidechain":false,"attachment":{"type":"hook"}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/r/a.txt","old_string":"hello\n","new_string":"hello\nworld\n"}}]}}),
            json!({"type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},"toolUseResult":{"filePath":"/r/a.txt","originalFile":"hello\n","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":2,"lines":[" hello","+world"]}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"id":"side","content":[{"type":"text","text":"subagent"}]}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m2","content":[{"type":"text","text":"Done."}]}}),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"<command-name>/clear</command-name>"}}),
            json!({"type":"user","isSidechain":false,"message":{"role":"user","content":"Write a long poem"}}),
            json!({"type":"assistant","isSidechain":false,"isAbortedMidStream":true,"message":{"id":"m3","content":[{"type":"text","text":"1. In the beginning"}]}}),
            json!({"type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}),
            json!({"type":"user","isSidechain":false,"promptSource":"system","origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification>done</task-notification>"}}),
            json!({"type":"cost-state","totalCostUSD":0.2}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    }

    fn parsed(history: &History) -> Vec<Value> {
        history
            .lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_transcript_becomes_the_lines_a_live_turn_would_have_made() {
        let history = convert(&transcript(), false);
        assert_eq!(history.turns, 3);
        let lines = parsed(&history);
        let kinds: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec![
                "mavi_history",
                "mavi_user",
                "assistant",
                "user",
                "assistant",
                "result",
                "mavi_user",
                "assistant",
                "user",
                "result",
                "mavi_user",
                "result",
                "mavi_history_end",
            ]
        );
        assert_eq!(lines[0]["turns"], 3);
        assert_eq!(
            lines[10]["automatic"], true,
            "a background task's report is not the person's words"
        );
        assert_eq!(lines[10]["text"], "");
        assert_eq!(lines[1]["text"], "Append world to a.txt");
        assert_eq!(lines[1]["turn"], 1);
        assert!(lines[1]["at"].as_i64().is_some());
        // The edit keeps its exact hunks under the wire's name, and loses the
        // whole-file copy, as a live line does.
        assert_eq!(
            lines[3]["tool_use_result"]["structuredPatch"][0]["lines"][1],
            "+world"
        );
        assert!(lines[3]["tool_use_result"].get("originalFile").is_none());
        assert_eq!(lines[5]["subtype"], "success");
        assert_eq!(lines[6]["turn"], 2);
        assert_eq!(
            lines[9]["subtype"], "error_during_execution",
            "an interrupted turn ends as one"
        );
        assert!(
            !history.lines.iter().any(|l| l.contains("subagent")),
            "side-chains are dropped"
        );
        assert!(
            !history.lines.iter().any(|l| l.contains("/clear")),
            "command plumbing is dropped"
        );
    }

    #[test]
    fn history_is_bounded_and_says_so() {
        let mut text = String::new();
        for i in 0..(MAX_LINES + 10) {
            text.push_str(
                &json!({"type":"user","message":{"role":"user","content":format!("prompt {i}")}})
                    .to_string(),
            );
            text.push('\n');
        }
        let history = convert(&text, false);
        let lines = parsed(&history);
        assert_eq!(lines[0]["truncated"], true);
        assert!(history.lines.len() <= MAX_LINES + 2);
        assert_eq!(history.turns as usize, MAX_LINES + 10);
    }

    #[test]
    fn a_cut_read_drops_the_partial_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, "aaaaaaaaaa\nbb\ncc\n").unwrap();
        let (text, cut) = read_tail(&path, 8).unwrap();
        assert!(cut);
        assert_eq!(text, "bb\ncc\n");
        let (whole, cut) = read_tail(&path, 1024).unwrap();
        assert!(!cut);
        assert!(whole.starts_with("aaaa"));
    }

    #[test]
    fn credential_shapes_in_history_are_redacted() {
        let token = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let text =
            json!({"type":"user","message":{"role":"user","content":format!("use {token}")}})
                .to_string();
        let history = convert(&text, false);
        assert!(!history.lines.iter().any(|l| l.contains(&token)));
    }

    #[test]
    fn resumed_user_messages_with_image_blocks_preserve_text_and_lightweight_attachments() {
        let transcript = [
            json!({
                "type": "user",
                "isSidechain": false,
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgoAAAANSUhEUg=="}},
                        {"type": "text", "text": "What is wrong in this screenshot?"}
                    ]
                }
            }),
            json!({
                "type": "assistant",
                "isSidechain": false,
                "message": {"id": "a1", "content": [{"type": "text", "text": "Look at line 4."}]}
            }),
            json!({
                "type": "user",
                "isSidechain": false,
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "/9j/4AAQ"}},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/webp", "data": "UklGRg=="}}
                    ]
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");

        let history = convert(&transcript, false);
        assert_eq!(history.turns, 2);
        let lines = parsed(&history);
        let user1 = &lines[1];
        assert_eq!(user1["type"], "mavi_user");
        assert_eq!(user1["text"], "What is wrong in this screenshot?");
        assert_eq!(user1["attachments"][0]["kind"], "image");
        assert_eq!(user1["attachments"][0]["mimeType"], "image/png");
        assert_eq!(user1["attachments"][0]["name"], "image.png");
        assert!(user1["attachments"][0].get("previewDataUrl").is_none());

        let user2 = lines
            .iter()
            .find(|l| l["type"] == "mavi_user" && l["turn"] == 2)
            .expect("image-only user turn is preserved");
        assert_eq!(user2["text"], "");
        assert_eq!(user2["attachments"].as_array().unwrap().len(), 2);
        assert_eq!(user2["attachments"][0]["name"], "image-1.jpg");
        assert_eq!(user2["attachments"][1]["name"], "image-2.webp");
        assert!(
            !history.lines.iter().any(|l| l.contains("iVBORw0KGgo")),
            "raw base64 is never placed in history timeline lines"
        );
    }
    #[test]
    fn a_remote_listing_picks_the_directory_s_own_project() {
        let id = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let listing = format!(
            "/home/me/work/app\n/home/me/app-link\n/home/me/.claude/projects/-home-me-other/{id}.jsonl\n/home/me/.claude-b/projects/-home-me-work-app/{id}.jsonl\n"
        );
        assert_eq!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Found(format!(
                "/home/me/.claude-b/projects/-home-me-work-app/{id}.jsonl"
            ))
        );
        // The logical spelling counts too, as a local resume's given path does.
        let listing = format!("/real/app\n/home/me/app\n/c/projects/-home-me-app/{id}.jsonl\n");
        assert!(matches!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Found(_)
        ));
        let listing = format!("/home/me/app\n/home/me/app\n/c/projects/-elsewhere/{id}.jsonl\n");
        assert_eq!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Elsewhere
        );
        assert_eq!(
            pick_remote_transcript("/home/me/app\n/home/me/app\n", id).unwrap(),
            RemoteTranscript::Absent
        );
        // Lines that are not a transcript in a projects directory are ignored.
        let listing = format!(
            "/home/me/app\n/home/me/app\nrelative/projects/-home-me-app/{id}.jsonl\n/c/notprojects/-home-me-app/{id}.jsonl\n/c/projects/-home-me-app/other.jsonl\n"
        );
        assert_eq!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Absent
        );
        // No directory line: the host did not answer as the script does.
        assert!(pick_remote_transcript("", id).is_err());
        assert!(pick_remote_transcript("not a path\n", id).is_err());
    }

    #[test]
    fn a_remote_tail_answer_needs_its_size_line() {
        assert_eq!(
            parse_remote_tail(b"5\nabcde", 10).unwrap(),
            ("abcde".into(), false)
        );
        assert_eq!(
            parse_remote_tail(b"  20\nfrag\nwhole\n", 10).unwrap(),
            ("whole\n".into(), true)
        );
        assert!(parse_remote_tail(b"", 10).is_err());
        assert!(parse_remote_tail(b"no size\nx", 10).is_err());
    }

    #[test]
    fn journal_rejects_path_traversal_keys() {
        let dir = std::env::temp_dir().join("mavi-journal-invalid-key-test");
        assert!(!valid_journal_key(""));
        assert!(!valid_journal_key("../escape"));
        assert!(!valid_journal_key("a/b"));
        assert!(valid_journal_key("codex_thread-123"));
        assert!(append_journal_line_in(&dir, "../escape", "{}").is_err());
        assert!(load_journal_in(&dir, "../escape").is_err());
    }

    #[test]
    fn journal_appends_redacts_skips_deltas_and_reloads_bounded() {
        let dir = std::env::temp_dir().join(format!(
            "mavi-journal-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let key = "thread_codex_1";

        // User turn with a secret that wire::prepare must redact.
        let user_line = wire::synthetic(
            "mavi_user",
            json!({ "text": "Use token ghp_123456789012345678901234567890123456", "turn": 1 }),
        );
        // Live delta (should be dropped).
        let live_delta = wire::canonical_event(&wire::CanonicalEvent::TextDelta {
            text: "Hel".into(),
            message_id: None,
            block_index: None,
            parent_tool_use_id: None,
            final_block: false,
        });
        // Final block (should be kept).
        let final_text = wire::canonical_event(&wire::CanonicalEvent::TextDelta {
            text: "Hello world".into(),
            message_id: Some("m-1".into()),
            block_index: Some(0),
            parent_tool_use_id: None,
            final_block: true,
        });
        // Turn end (should be kept and marked history=true on reload).
        let turn_end = wire::canonical_event(&wire::CanonicalEvent::TurnEnd {
            subtype: "success".into(),
            is_error: false,
            duration_ms: None,
            total_cost_usd: Some(0.05),
            backend: Some("codex".into()),
            history: false,
        });
        // Exit marker (should be skipped).
        let exit_line = wire::synthetic("mavi_exit", json!({ "reason": "stopped" }));

        for line in [&user_line, &live_delta, &final_text, &turn_end, &exit_line] {
            append_journal_line_in(&dir, key, line).unwrap();
        }

        let raw_disk = std::fs::read_to_string(dir.join(format!("{key}.ndjson"))).unwrap();
        assert!(!raw_disk.contains("ghp_123456789012345678901234567890123456"));
        assert!(!raw_disk.contains("mavi_exit"));
        assert!(!raw_disk.contains("\"final_block\":false"));

        let hist = load_journal_in(&dir, key).unwrap();
        assert_eq!(hist.turns, 1);
        // mavi_history + user + final_text + turn_end + mavi_history_end
        assert_eq!(hist.lines.len(), 5);
        let head: Value = serde_json::from_str(&hist.lines[0]).unwrap();
        assert_eq!(head["type"], "mavi_history");
        assert_eq!(head["source"], "journal");
        assert_eq!(head["turns"], 1);
        let end_ev: Value = serde_json::from_str(&hist.lines[3]).unwrap();
        assert_eq!(end_ev["kind"], "turn_end");
        assert_eq!(end_ev["history"], true);

        // Bounded reload truncates to max_lines and sets truncated=true.
        let bounded = load_journal_in_bounded(&dir, key, MAX_READ_BYTES, 2).unwrap();
        let bounded_head: Value = serde_json::from_str(&bounded.lines[0]).unwrap();
        assert_eq!(bounded_head["truncated"], true);
        assert_eq!(bounded.lines.len(), 4); // head + 2 lines + tail

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod real_transcript {
    /// Converts a real transcript into the frontend's history fixture.
    /// `MAVI_TRANSCRIPT=<file> MAVI_HISTORY_OUT=<file> cargo test --lib -- --ignored mavi_history_dump`
    #[test]
    #[ignore]
    fn mavi_history_dump() {
        let (Ok(input), Ok(output)) = (
            std::env::var("MAVI_TRANSCRIPT"),
            std::env::var("MAVI_HISTORY_OUT"),
        ) else {
            return;
        };
        let text = std::fs::read_to_string(input).unwrap();
        let history = super::convert(&text, false);
        std::fs::write(output, history.lines.join("\n") + "\n").unwrap();
    }
}
