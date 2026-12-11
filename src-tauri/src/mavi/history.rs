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

/// Maximum number of transcript files scanned when listing past conversations.
const MAX_LISTED_TRANSCRIPTS: usize = 200;
/// Maximum bytes scanned from the head of a file to extract a preview / metadata.
const MAX_PREVIEW_BYTES: usize = 32 * 1024;
/// Maximum characters in a preview snippet.
const MAX_PREVIEW_CHARS: usize = 160;

/// Summary of one past MAVI / Claude / Codex transcript on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PastTranscriptSummary {
    pub session_id: String,
    pub source: String,
    pub bytes: u64,
    pub modified_ms: u64,
    pub preview: Option<String>,
    pub in_checkout_project: bool,
}

/// Read-only listing of past conversation transcripts for a repository.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PastTranscriptList {
    pub entries: Vec<PastTranscriptSummary>,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

/// One readable entry inside a read-only conversation transcript.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReadOnlyTranscriptEntry {
    pub role: String,
    pub text: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

/// Read-only view of a past conversation transcript (never spawns or resumes an agent).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReadOnlyTranscript {
    pub session_id: String,
    pub source: String,
    pub found: bool,
    pub in_checkout_project: bool,
    pub truncated: bool,
    pub bytes: u64,
    pub total_lines: usize,
    pub entries: Vec<ReadOnlyTranscriptEntry>,
    pub notice: Option<String>,
}

fn codex_sessions_roots() -> Vec<std::path::PathBuf> {
    if let Some(path) = std::env::var_os(crate::ingest::codex::ROOT_ENV).filter(|p| !p.is_empty()) {
        return vec![std::path::PathBuf::from(path)];
    }
    let home = std::env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|p| !p.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".codex"))
        });
    home.map(|h| vec![h.join("sessions")]).unwrap_or_default()
}

fn modified_ms_of(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn clip_preview(raw: &str) -> Option<String> {
    let redacted = crate::ledger::redact::text(raw);
    let compact: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return None;
    }
    let clipped: String = compact.chars().take(MAX_PREVIEW_CHARS).collect();
    if compact.chars().count() > MAX_PREVIEW_CHARS {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}

fn read_head_string(path: &Path, max_bytes: usize) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn claude_preview(path: &Path) -> Option<String> {
    let head = read_head_string(path, MAX_PREVIEW_BYTES)?;
    for line in head.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if entry.get("type").and_then(Value::as_str) == Some("user") {
            if let Some(prompt) = extract_prompt(&entry) {
                if let Some(p) = clip_preview(&prompt.text) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn collect_codex_files(
    dir: &Path,
    out: &mut Vec<(std::path::PathBuf, u64, u64)>,
    limit: usize,
    truncated: &mut bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= limit {
            *truncated = true;
            return;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        if meta.is_dir() {
            collect_codex_files(&path, out, limit, truncated);
        } else if meta.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push((path, meta.len(), modified_ms_of(&meta)));
        }
    }
}

fn codex_session_meta(path: &Path) -> Option<(String, String, Option<String>)> {
    let head = read_head_string(path, MAX_PREVIEW_BYTES)?;
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut preview: Option<String> = None;
    for line in head.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(Value::as_str);
        if kind == Some("session_meta") {
            if let Some(payload) = entry.get("payload") {
                session_id = payload.get("id").and_then(Value::as_str).map(str::to_owned);
                cwd = payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        } else if preview.is_none() && kind == Some("response_item") {
            if let Some(payload) = entry.get("payload") {
                if payload.get("role").and_then(Value::as_str) == Some("user") {
                    if let Some(text) = extract_codex_message_text(payload) {
                        preview = clip_preview(&text);
                    }
                }
            }
        }
        if session_id.is_some() && cwd.is_some() && preview.is_some() {
            break;
        }
    }
    Some((session_id?, cwd?, preview))
}

fn extract_codex_message_text(payload: &Value) -> Option<String> {
    if let Some(content) = payload.get("content") {
        if let Some(s) = content.as_str() {
            return Some(s.to_owned());
        }
        if let Some(arr) = content.as_array() {
            let mut texts = Vec::new();
            for item in arr {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    texts.push(t);
                }
            }
            if !texts.is_empty() {
                return Some(texts.join("\n"));
            }
        }
    }
    None
}

fn path_matches_root(candidate_cwd: &str, root: &Path, canon_root: &Path) -> bool {
    let cand = Path::new(candidate_cwd);
    if cand == root || cand == canon_root || cand.starts_with(root) || cand.starts_with(canon_root)
    {
        return true;
    }
    if let Ok(canon_cand) = cand.canonicalize() {
        return canon_cand == canon_root || canon_cand.starts_with(canon_root);
    }
    false
}

/// Lists past Claude Code and Codex transcripts for `root` in strictly
/// read-only mode. Never spawns an agent process.
pub(crate) fn list_past_transcripts(root: &Path) -> PastTranscriptList {
    let claude_dirs = claude_config_dirs();
    let codex_roots = codex_sessions_roots();
    list_past_transcripts_in(root, &claude_dirs.dirs, &codex_roots)
}

pub(crate) fn list_past_transcripts_in(
    root: &Path,
    claude_dirs: &[std::path::PathBuf],
    codex_roots: &[std::path::PathBuf],
) -> PastTranscriptList {
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut warnings = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut want_projects = Vec::new();
    for candidate in [&canon_root, &root.to_path_buf()] {
        let encoded = claude_project_dir_name(candidate);
        if !encoded.is_empty() && !want_projects.contains(&encoded) {
            want_projects.push(encoded);
        }
    }

    for config_dir in claude_dirs {
        for project in &want_projects {
            let project_dir = config_dir.join("projects").join(project);
            let read_dir = match std::fs::read_dir(&project_dir) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    warnings.push(format!("{}: {e}", project_dir.display()));
                    continue;
                }
            };
            for dir_entry in read_dir.flatten() {
                if entries.len() >= MAX_LISTED_TRANSCRIPTS {
                    truncated = true;
                    break;
                }
                let Ok(meta) = dir_entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let path = dir_entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let key = format!("claude:{stem}");
                if !seen_ids.insert(key) {
                    continue;
                }
                entries.push(PastTranscriptSummary {
                    session_id: stem.to_owned(),
                    source: "claude".into(),
                    bytes: meta.len(),
                    modified_ms: modified_ms_of(&meta),
                    preview: claude_preview(&path),
                    in_checkout_project: true,
                });
            }
        }
    }

    let mut codex_files = Vec::new();
    for codex_root in codex_roots {
        collect_codex_files(
            codex_root,
            &mut codex_files,
            MAX_LISTED_TRANSCRIPTS * 2,
            &mut truncated,
        );
    }
    codex_files.sort_by_key(|a| std::cmp::Reverse(a.2));
    for (path, bytes, modified_ms) in codex_files {
        if entries.len() >= MAX_LISTED_TRANSCRIPTS {
            truncated = true;
            break;
        }
        let Some((session_id, cwd, preview)) = codex_session_meta(&path) else {
            continue;
        };
        if !path_matches_root(&cwd, root, &canon_root) {
            continue;
        }
        let key = format!("codex:{session_id}");
        if !seen_ids.insert(key) {
            continue;
        }
        entries.push(PastTranscriptSummary {
            session_id,
            source: "codex".into(),
            bytes,
            modified_ms,
            preview,
            in_checkout_project: true,
        });
    }

    entries.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    PastTranscriptList {
        entries,
        truncated,
        warnings,
    }
}

fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn find_codex_transcript_in(
    codex_roots: &[std::path::PathBuf],
    session_id: &str,
) -> Option<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut ignored = false;
    for root in codex_roots {
        collect_codex_files(root, &mut files, MAX_LISTED_TRANSCRIPTS * 4, &mut ignored);
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.2));
    for (path, _, _) in &files {
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(session_id))
        {
            return Some(path.clone());
        }
    }
    for (path, _, _) in files {
        if let Some((meta_id, _, _)) = codex_session_meta(&path) {
            if meta_id == session_id {
                return Some(path);
            }
        }
    }
    None
}

fn history_to_readonly_entries(history: &History) -> (Vec<ReadOnlyTranscriptEntry>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    for line in &history.lines {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match val.get("type").and_then(Value::as_str) {
            Some("mavi_history") => {
                if val.get("truncated").and_then(Value::as_bool) == Some(true) {
                    truncated = true;
                }
            }
            Some("mavi_user") => {
                let text = val
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !text.is_empty() {
                    entries.push(ReadOnlyTranscriptEntry {
                        role: "user".into(),
                        text,
                        tool_name: None,
                        is_error: false,
                        timestamp: val
                            .get("at")
                            .and_then(Value::as_u64)
                            .map(|ms| ms.to_string()),
                    });
                }
            }
            Some("assistant") => {
                if let Some(blocks) = val.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                let text = block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .trim();
                                if !text.is_empty() {
                                    entries.push(ReadOnlyTranscriptEntry {
                                        role: "assistant".into(),
                                        text: text.to_owned(),
                                        tool_name: None,
                                        is_error: false,
                                        timestamp: None,
                                    });
                                }
                            }
                            Some("tool_use") => {
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_owned();
                                let input_preview = block
                                    .get("input")
                                    .map(|v| v.to_string())
                                    .unwrap_or_default();
                                entries.push(ReadOnlyTranscriptEntry {
                                    role: "tool".into(),
                                    text: input_preview,
                                    tool_name: Some(name),
                                    is_error: false,
                                    timestamp: None,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some("user") => {
                if let Some(blocks) = val.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let is_error = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let text = match block.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(other) => other.to_string(),
                                None => String::new(),
                            };
                            entries.push(ReadOnlyTranscriptEntry {
                                role: "tool".into(),
                                text,
                                tool_name: Some("tool_result".into()),
                                is_error,
                                timestamp: None,
                            });
                        } else if block.get("type").and_then(Value::as_str) == Some("text") {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !text.is_empty() {
                                entries.push(ReadOnlyTranscriptEntry {
                                    role: "system".into(),
                                    text: text.to_owned(),
                                    tool_name: None,
                                    is_error: false,
                                    timestamp: None,
                                });
                            }
                        }
                    }
                }
            }
            Some("system")
                if val.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
            {
                entries.push(ReadOnlyTranscriptEntry {
                    role: "system".into(),
                    text: "Conversation compacted.".into(),
                    tool_name: None,
                    is_error: false,
                    timestamp: None,
                });
            }
            _ => {}
        }
    }
    (entries, truncated)
}

fn parse_codex_readonly_entries(text: &str, cut: bool) -> (Vec<ReadOnlyTranscriptEntry>, bool) {
    let mut entries = Vec::new();
    let mut truncated = cut;
    for line in text.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let ts = val
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if val.get("type").and_then(Value::as_str) != Some("response_item") {
            continue;
        }
        let Some(payload) = val.get("payload") else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("message") => {
                let role = match payload.get("role").and_then(Value::as_str) {
                    Some("user") => "user",
                    Some("assistant") => "assistant",
                    _ => "system",
                };
                if let Some(raw) = extract_codex_message_text(payload) {
                    let redacted = crate::ledger::redact::text(&raw);
                    if !redacted.trim().is_empty() {
                        entries.push(ReadOnlyTranscriptEntry {
                            role: role.into(),
                            text: redacted,
                            tool_name: None,
                            is_error: false,
                            timestamp: ts,
                        });
                    }
                }
            }
            Some("function_call") | Some("custom_tool_call") | Some("local_shell_call") => {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let raw = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                entries.push(ReadOnlyTranscriptEntry {
                    role: "tool".into(),
                    text: crate::ledger::redact::text(&raw),
                    tool_name: Some(name),
                    is_error: false,
                    timestamp: ts,
                });
            }
            Some("function_call_output") | Some("custom_tool_call_output") => {
                let raw = payload
                    .get("output")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                entries.push(ReadOnlyTranscriptEntry {
                    role: "tool".into(),
                    text: crate::ledger::redact::text(&raw),
                    tool_name: Some("tool_output".into()),
                    is_error: false,
                    timestamp: ts,
                });
            }
            _ => {}
        }
    }
    if entries.len() > MAX_LINES {
        entries.drain(..entries.len() - MAX_LINES);
        truncated = true;
    }
    (entries, truncated)
}

/// Loads a past Claude Code or Codex transcript in strictly read-only mode.
/// Preserves [`MAX_READ_BYTES`], [`MAX_LINES`], and secret redaction defaults.
pub(crate) fn read_past_transcript(
    root: &Path,
    session_id: &str,
    source: Option<&str>,
) -> Result<ReadOnlyTranscript, String> {
    let claude_dirs = claude_config_dirs();
    let codex_roots = codex_sessions_roots();
    read_past_transcript_in(root, session_id, source, &claude_dirs, &codex_roots)
}

pub(crate) fn read_past_transcript_in(
    root: &Path,
    session_id: &str,
    source: Option<&str>,
    claude_dirs: &crate::workbench::conversation::ClaudeConfigDirs,
    codex_roots: &[std::path::PathBuf],
) -> Result<ReadOnlyTranscript, String> {
    let trimmed = session_id.trim();
    if !is_safe_session_id(trimmed) {
        return Err("Invalid conversation session id.".into());
    }
    let prefer_codex = source.is_some_and(|s| s.eq_ignore_ascii_case("codex"));

    if !prefer_codex {
        match locate_claude_transcript_in(claude_dirs, trimmed, Some(root)) {
            ClaudeTranscriptLocation::Found {
                path,
                in_checkout_project,
            } => {
                let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let (text, cut) = read_tail(&path, MAX_READ_BYTES)
                    .map_err(|e| format!("Couldn't read the transcript: {e}"))?;
                let history = convert(&text, cut);
                let total_lines = history.lines.len();
                let (entries, truncated) = history_to_readonly_entries(&history);
                let mut notices = Vec::new();
                if !in_checkout_project {
                    notices.push("Saved for another checkout directory; opened read-only.");
                }
                if truncated {
                    notices
                        .push("Showing the newest portion within read-only size and line bounds.");
                }
                let notice = if notices.is_empty() {
                    None
                } else {
                    Some(notices.join(" "))
                };
                return Ok(ReadOnlyTranscript {
                    session_id: trimmed.to_owned(),
                    source: "claude".into(),
                    found: true,
                    in_checkout_project,
                    truncated,
                    bytes,
                    total_lines,
                    entries,
                    notice,
                });
            }
            ClaudeTranscriptLocation::Unknown(why) if source == Some("claude") => {
                return Err(format!("Couldn't look for the transcript: {why}"));
            }
            _ => {}
        }
    }

    if let Some(path) = find_codex_transcript_in(codex_roots, trimmed) {
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let in_checkout_project = codex_session_meta(&path)
            .is_some_and(|(_, cwd, _)| path_matches_root(&cwd, root, &canon_root));
        let (text, cut) = read_tail(&path, MAX_READ_BYTES)
            .map_err(|e| format!("Couldn't read the Codex transcript: {e}"))?;
        let (entries, truncated) = parse_codex_readonly_entries(&text, cut);
        let total_lines = entries.len();
        let notice = if truncated {
            Some("Showing the newest portion within read-only size and line bounds.".into())
        } else if !in_checkout_project {
            Some("Saved for another checkout directory; opened read-only.".into())
        } else {
            None
        };
        return Ok(ReadOnlyTranscript {
            session_id: trimmed.to_owned(),
            source: "codex".into(),
            found: true,
            in_checkout_project,
            truncated,
            bytes,
            total_lines,
            entries,
            notice,
        });
    }

    Ok(ReadOnlyTranscript {
        session_id: trimmed.to_owned(),
        source: source.unwrap_or("unknown").to_owned(),
        found: false,
        in_checkout_project: false,
        truncated: false,
        bytes: 0,
        total_lines: 0,
        entries: Vec::new(),
        notice: Some(
            "No saved Claude Code or Codex transcript file was found on disk for this session id."
                .into(),
        ),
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
    fn list_and_read_past_transcripts_covers_claude_codex_redaction_and_missing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let claude_cfg = tmp.path().join("claude-cfg");
        let project_name = claude_project_dir_name(&repo.canonicalize().unwrap_or(repo.clone()));
        let claude_proj = claude_cfg.join("projects").join(&project_name);
        std::fs::create_dir_all(&claude_proj).unwrap();

        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let claude_id = "11111111-1111-1111-1111-111111111111";
        let claude_jsonl = [
            json!({"type":"user","isSidechain":false,"timestamp":"2026-11-23T06:33:40.000Z","message":{"role":"user","content":format!("Inspect token {secret}")}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m1","content":[{"type":"text","text":"Checked it safely."}]}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(claude_proj.join(format!("{claude_id}.jsonl")), claude_jsonl).unwrap();

        let codex_root = tmp.path().join("codex-sessions");
        let codex_day = codex_root.join("2026").join("11").join("23");
        std::fs::create_dir_all(&codex_day).unwrap();
        let codex_id = "codex-thread-42";
        let codex_jsonl = [
            json!({"timestamp":"2026-11-23T07:00:00Z","type":"session_meta","payload":{"id":codex_id,"cwd":repo.to_string_lossy()}}),
            json!({"timestamp":"2026-11-23T07:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Run tests"}]}}),
            json!({"timestamp":"2026-11-23T07:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All green."}]}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(
            codex_day.join(format!("rollout-2026-{codex_id}.jsonl")),
            codex_jsonl,
        )
        .unwrap();

        let list = list_past_transcripts_in(&repo, &[claude_cfg.clone()], &[codex_root.clone()]);
        assert_eq!(list.entries.len(), 2);
        let claude_item = list
            .entries
            .iter()
            .find(|e| e.session_id == claude_id)
            .unwrap();
        assert_eq!(claude_item.source, "claude");
        assert!(!claude_item
            .preview
            .as_deref()
            .unwrap_or("")
            .contains(&secret));

        let codex_item = list
            .entries
            .iter()
            .find(|e| e.session_id == codex_id)
            .unwrap();
        assert_eq!(codex_item.source, "codex");

        let claude_dirs = crate::workbench::conversation::ClaudeConfigDirs {
            dirs: vec![claude_cfg],
            error: None,
        };
        let read_claude = read_past_transcript_in(
            &repo,
            claude_id,
            Some("claude"),
            &claude_dirs,
            &[codex_root.clone()],
        )
        .expect("read claude");
        assert!(read_claude.found);
        assert_eq!(read_claude.source, "claude");
        assert!(read_claude
            .entries
            .iter()
            .all(|e| !e.text.contains(&secret)));
        assert!(read_claude
            .entries
            .iter()
            .any(|e| e.role == "assistant" && e.text.contains("Checked it safely")));

        let read_codex = read_past_transcript_in(
            &repo,
            codex_id,
            Some("codex"),
            &claude_dirs,
            &[codex_root.clone()],
        )
        .expect("read codex");
        assert!(read_codex.found);
        assert_eq!(read_codex.source, "codex");
        assert!(read_codex
            .entries
            .iter()
            .any(|e| e.role == "assistant" && e.text.contains("All green")));

        let missing = read_past_transcript_in(
            &repo,
            "missing-session-999",
            None,
            &claude_dirs,
            &[codex_root],
        )
        .expect("missing returns structured answer");
        assert!(!missing.found);
        assert!(missing.notice.is_some());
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
