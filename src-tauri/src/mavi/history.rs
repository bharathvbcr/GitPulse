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
//! `toolUseResult` field becomes the wire's `tool_use_result`), subagent
//! side-chain `tool_use` and `tool_result` blocks (with `parent_tool_use_id`),
//! interruption markers, and compaction boundaries. Dropped: side-chain prose,
//! thinking blocks, and subagent prompts, attachments, queue and cost
//! bookkeeping, meta and local-command entries.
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
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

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
    /// Cumulative USD cost recorded in transcript `cost-state` entries.
    pub cost_usd: f64,
    /// Whether the transcript exceeded `MAX_READ_BYTES` or `MAX_LINES`.
    pub truncated: bool,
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
    /// Claude Code saved no transcript with this id on the host.
    Absent,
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
        RemoteTranscript::Absent => return Ok(RemoteLoad::Absent),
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
                            element_context: None,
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

fn parent_tool_use_id(entry: &Value) -> Option<&str> {
    entry
        .get("parent_tool_use_id")
        .or_else(|| entry.get("parentToolUseId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Returns a copy of `entry.message` whose `content` array keeps only blocks
/// matching `block_type`, or `None` if no such blocks exist.
fn filtered_message_blocks(entry: &Value, block_type: &str) -> Option<Value> {
    let message = entry.get("message")?.as_object()?;
    let blocks = message.get("content")?.as_array()?;
    let kept: Vec<Value> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some(block_type))
        .cloned()
        .collect();
    if kept.is_empty() {
        return None;
    }
    let mut filtered = message.clone();
    filtered.insert("content".into(), Value::Array(kept));
    Some(Value::Object(filtered))
}

/// Converts transcript text into timeline lines. Pure, so it is tested
/// against real transcript shapes.
pub(crate) fn convert(text: &str, cut: bool) -> History {
    let mut out: Vec<String> = Vec::new();
    let mut turns: u32 = 0;
    let mut cost_usd: f64 = 0.0;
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
        let is_sidechain = entry.get("isSidechain").and_then(Value::as_bool) == Some(true);
        let parent_id = parent_tool_use_id(&entry);
        if is_sidechain {
            match entry.get("type").and_then(Value::as_str) {
                Some("assistant") => {
                    if let Some(message) = filtered_message_blocks(&entry, "tool_use") {
                        let mut line = json!({"type": "assistant", "message": message});
                        if let Some(pid) = parent_id {
                            line["parent_tool_use_id"] = json!(pid);
                        }
                        out.push(line.to_string());
                    }
                }
                Some("user") => {
                    if let Some(message) = filtered_message_blocks(&entry, "tool_result") {
                        let mut line = json!({"type": "user", "message": message});
                        if let Some(result) = entry.get("toolUseResult").filter(|r| r.is_object()) {
                            line["tool_use_result"] = result.clone();
                        }
                        if let Some(pid) = parent_id {
                            line["parent_tool_use_id"] = json!(pid);
                        }
                        out.push(line.to_string());
                    }
                }
                _ => {}
            }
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
                    if let Some(pid) = parent_id {
                        line["parent_tool_use_id"] = json!(pid);
                    }
                    out.push(line.to_string());
                }
            }
            Some("assistant") => {
                if let Some(message) = entry.get("message").filter(|m| m.is_object()) {
                    let mut line = json!({"type": "assistant", "message": message});
                    if let Some(pid) = parent_id {
                        line["parent_tool_use_id"] = json!(pid);
                    }
                    out.push(line.to_string());
                }
            }
            Some("system")
                if entry.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
            {
                out.push(json!({"type": "system", "subtype": "compact_boundary"}).to_string());
            }
            Some("cost-state") => {
                if let Some(cost) = entry
                    .get("totalCostUSD")
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                {
                    cost_usd = cost_usd.max(cost);
                }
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
    lines.push(wire::synthetic(
        "mavi_history_end",
        json!({"turns": turns, "cost_usd": cost_usd}),
    ));
    History {
        lines,
        turns,
        cost_usd,
        truncated,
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
        cost_usd: 0.0,
        truncated: false,
        resumed: None,
    }
}

/// Optional environment override for tests so transcript archives never touch
/// the user's real Waylode application data directory.
pub(crate) const ARCHIVE_DIR_ENV: &str = "WAYLODE_MAVI_TRANSCRIPT_DIR";

/// Per-thread archive file size cap (4 MiB). When exceeded, older lines are
/// trimmed on a line boundary so disk growth stays bounded.
pub(crate) const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

/// Target size after trimming an oversized archive file (3 MiB).
const ARCHIVE_TRIM_TARGET_BYTES: usize = 3 * 1024 * 1024;

fn archive_root() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os(ARCHIVE_DIR_ENV) {
        if !dir.is_empty() {
            return Some(std::path::PathBuf::from(dir));
        }
    }
    crate::tool_config::default_config_dir().map(|d| d.join("mavi-transcripts"))
}

/// Validates and normalizes an archive key (thread key or conversation id) so
/// it can safely name a single `.jsonl` file inside the archive directory.
pub(crate) fn sanitize_archive_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed.starts_with('.') || trimmed.contains("..") {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn archive_path_in(root: &Path, archive_key: &str) -> Option<std::path::PathBuf> {
    let safe = sanitize_archive_key(archive_key)?;
    Some(root.join(format!("{safe}.jsonl")))
}

/// Whether a prepared timeline line should be persisted into the backend-neutral
/// transcript archive. Drops ephemeral streaming deltas and prior history
/// wrapper markers so repeated resumes never nest markers.
fn should_archive_line(line: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    match v.get("type").and_then(Value::as_str) {
        Some("stream_event")
        | Some("mavi_history")
        | Some("mavi_history_end")
        | Some("mavi_reconnecting")
        | Some("mavi_reconnected")
        | Some("mavi_exit") => false,
        Some(_) => true,
        None => false,
    }
}

/// Appends one already-prepared (slimmed & redacted) timeline line to the
/// backend-neutral archive for `archive_key`, keeping file size bounded.
pub(crate) fn append_archive_line(archive_key: &str, line: &str) {
    let Some(root) = archive_root() else {
        return;
    };
    append_archive_line_in(&root, archive_key, line);
}

pub(crate) fn append_archive_line_in(root: &Path, archive_key: &str, line: &str) {
    if !should_archive_line(line) {
        return;
    }
    let Some(path) = archive_path_in(root, archive_key) else {
        return;
    };
    if std::fs::create_dir_all(root).is_err() {
        return;
    }
    // Always re-run through wire::prepare so no unredacted secret can land on disk.
    let prepared = wire::prepare(line.to_owned());
    if !prepared.keep {
        return;
    }
    use std::io::Write;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    if writeln!(file, "{}", prepared.text).is_err() {
        return;
    }
    let len = file.metadata().map(|m| m.len() as usize).unwrap_or(0);
    drop(file);
    if len > MAX_ARCHIVE_BYTES {
        let _ = trim_archive_file(&path, ARCHIVE_TRIM_TARGET_BYTES);
    }
}

fn trim_archive_file(path: &Path, target_bytes: usize) -> std::io::Result<()> {
    let (tail, _) = read_tail(path, target_bytes as u64)?;
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, tail)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Loads earlier turns from the backend-neutral transcript archive for Codex
/// and ACP threads, checking the candidate keys in order (e.g. `resume` id,
/// then stable `thread_key`).
pub(crate) fn load_archive_any(keys: &[&str]) -> Option<History> {
    let root = archive_root()?;
    for key in keys {
        if let Some(history) = load_archive_in(&root, key) {
            return Some(history);
        }
    }
    None
}

pub(crate) fn load_archive_in(root: &Path, archive_key: &str) -> Option<History> {
    let path = archive_path_in(root, archive_key)?;
    if !path.is_file() {
        return None;
    }
    let (text, cut) = read_tail(&path, MAX_READ_BYTES).ok()?;
    convert_archive(&text, cut)
}

/// Converts archived Mavi NDJSON lines into a [`History`] ready to seed the
/// session replay ring on resume.
pub(crate) fn convert_archive(text: &str, cut: bool) -> Option<History> {
    let mut out: Vec<String> = Vec::new();
    let mut turns: u32 = 0;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if matches!(
            kind,
            "" | "stream_event" | "mavi_history" | "mavi_history_end" | "mavi_exit"
        ) {
            continue;
        }
        if kind == "mavi_user" {
            turns += 1;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("history".into(), json!(true));
                obj.insert("turn".into(), json!(turns));
            }
        } else if kind == "result" {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("mavi_history".into(), json!(true));
            }
        }
        out.push(value.to_string());
    }
    if out.is_empty() {
        return None;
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
    Some(History {
        lines,
        turns,
        // Archived `result` lines are replayed as-is, so their spend is
        // recounted from them rather than seeded here.
        cost_usd: 0.0,
        truncated,
        resumed: None,
    })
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
            "side-chain prose is dropped"
        );
        assert!(
            !history.lines.iter().any(|l| l.contains("/clear")),
            "command plumbing is dropped"
        );
        assert!((history.cost_usd - 0.2).abs() < 1e-9);
        assert_eq!(lines.last().unwrap()["type"], "mavi_history_end");
        assert!((lines.last().unwrap()["cost_usd"].as_f64().unwrap() - 0.2).abs() < 1e-9);
    }

    #[test]
    fn cost_state_tracks_highest_valid_total_and_ignores_invalid_values() {
        let text = [
            json!({"type":"user","message":{"role":"user","content":"hi"}}),
            json!({"type":"cost-state","totalCostUSD":0.0042}),
            json!({"type":"cost-state","totalCostUSD":-5.0}),
            json!({"type":"cost-state","totalCostUSD":"bad"}),
            json!({"type":"cost-state","totalCostUSD":0.15}),
            json!({"type":"cost-state","totalCostUSD":0.05}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let history = convert(&text, false);
        assert!((history.cost_usd - 0.15).abs() < 1e-9);
        let lines = parsed(&history);
        let end = lines.last().unwrap();
        assert_eq!(end["type"], "mavi_history_end");
        assert!((end["cost_usd"].as_f64().unwrap() - 0.15).abs() < 1e-9);

        let no_cost = convert(
            &json!({"type":"user","message":{"role":"user","content":"hi"}}).to_string(),
            false,
        );
        assert_eq!(no_cost.cost_usd, 0.0);
    }

    #[test]
    fn sidechain_tool_calls_keep_parent_id_while_prose_and_prompts_stay_dropped() {
        let transcript = [
            json!({"type":"user","isSidechain":false,"message":{"role":"user","content":"Inspect the repo"}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m1","content":[{"type":"tool_use","id":"task1","name":"Task","input":{"description":"Explore files"}}]}}),
            // Subagent prompt (must be dropped and must not increment turns).
            json!({"type":"user","isSidechain":true,"parentToolUseId":"task1","message":{"role":"user","content":"Explore the files for me"}}),
            // Subagent assistant with mixed thinking, text, and tool_use: only tool_use is kept.
            json!({"type":"assistant","isSidechain":true,"parentToolUseId":"task1","message":{"id":"sm1","content":[{"type":"thinking","thinking":"secret subagent thought"},{"type":"text","text":"subagent prose"},{"type":"tool_use","id":"sub1","name":"Edit","input":{"file_path":"/r/b.txt","old_string":"a","new_string":"b"}}]}}),
            // Subagent tool_result with snake_case parent_tool_use_id and toolUseResult.
            json!({"type":"user","isSidechain":true,"parent_tool_use_id":"task1","message":{"role":"user","content":[{"type":"text","text":"ignored sidechain text"},{"type":"tool_result","tool_use_id":"sub1","content":"updated"}]},"toolUseResult":{"filePath":"/r/b.txt","originalFile":"a","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-a","+b"]}]}}),
            // Subagent prose-only assistant (must be dropped).
            json!({"type":"assistant","isSidechain":true,"parent_tool_use_id":"task1","message":{"id":"sm2","content":[{"type":"text","text":"subagent final answer"}]}}),
            // Parent Task tool_result.
            json!({"type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"task1","content":"found everything"}]}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");

        let history = convert(&transcript, false);
        assert_eq!(
            history.turns, 1,
            "sidechain prompts must not increment turns"
        );
        let lines = parsed(&history);
        let kinds: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec![
                "mavi_history",
                "mavi_user",
                "assistant", // Task tool_use
                "assistant", // sidechain sub1 tool_use
                "user",      // sidechain sub1 tool_result
                "user",      // parent task1 tool_result
                "result",
                "mavi_history_end",
            ]
        );
        // Sidechain assistant kept only tool_use and propagated parent_tool_use_id.
        assert_eq!(lines[3]["parent_tool_use_id"], "task1");
        let sub_blocks = lines[3]["message"]["content"].as_array().unwrap();
        assert_eq!(sub_blocks.len(), 1);
        assert_eq!(sub_blocks[0]["type"], "tool_use");
        assert_eq!(sub_blocks[0]["id"], "sub1");
        // Sidechain user kept only tool_result, parent_tool_use_id, and slimmed tool_use_result.
        assert_eq!(lines[4]["parent_tool_use_id"], "task1");
        let res_blocks = lines[4]["message"]["content"].as_array().unwrap();
        assert_eq!(res_blocks.len(), 1);
        assert_eq!(res_blocks[0]["type"], "tool_result");
        assert_eq!(res_blocks[0]["tool_use_id"], "sub1");
        assert_eq!(
            lines[4]["tool_use_result"]["structuredPatch"][0]["lines"][1],
            "+b"
        );
        assert!(lines[4]["tool_use_result"].get("originalFile").is_none());
        // Sidechain prose, thinking, and prompts were all dropped.
        assert!(!history
            .lines
            .iter()
            .any(|l| l.contains("Explore the files")));
        assert!(!history
            .lines
            .iter()
            .any(|l| l.contains("secret subagent thought")));
        assert!(!history.lines.iter().any(|l| l.contains("subagent prose")));
        assert!(!history
            .lines
            .iter()
            .any(|l| l.contains("subagent final answer")));
        assert!(!history
            .lines
            .iter()
            .any(|l| l.contains("ignored sidechain text")));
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
    fn backend_neutral_archive_roundtrips_and_redacts_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let key = "thr-codex-archive-1";
        let secret = "sk-ant-api03-1234567890abcdef1234567890abcdef1234567890";
        let user_line = wire::synthetic(
            "mavi_user",
            serde_json::json!({ "text": format!("use key {secret}") }),
        );
        let assistant_line = serde_json::json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "Done." }] }
        })
        .to_string();
        let result_line = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false
        })
        .to_string();
        append_archive_line_in(dir.path(), key, &user_line);
        append_archive_line_in(dir.path(), key, &assistant_line);
        append_archive_line_in(dir.path(), key, &result_line);

        let loaded = load_archive_in(dir.path(), key).expect("archive should load");
        assert_eq!(loaded.turns, 1);
        assert!(loaded.lines.len() >= 3);
        let joined = loaded.lines.join("\n");
        assert!(
            !joined.contains(secret),
            "secret must be redacted before landing in archive"
        );
        assert!(joined.contains("Done."));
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
