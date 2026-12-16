//! Sliding-window ingestion over `crate::ingest::transcript::Reader`.
//!
//! Extracts only observable action metadata (`session.edit`, `session.command`,
//! `session.usage`), [`CallResult`], and [`TokenUsage`] — respecting
//! `transcript.rs`'s privacy invariant of never reading private assistant prose
//! or model reasoning.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ingest::transcript::{CallResult, LineOutcome, Reader, TokenUsage, ToolCall};

/// Compact observable event stored in a session's sliding window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowEvent {
    pub seq: usize,
    pub session_id: String,
    pub ts_utc: String,
    /// One of `session.edit`, `session.command`, or `session.usage`.
    pub action: String,
    pub tool: String,
    /// File path for edits, command string for shell calls, or message id for usage.
    pub object: String,
    pub cwd: String,
    /// `"ok"`, `"error"`, or `"unobserved"`.
    pub result: String,
    pub duration_ms: Option<i64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

impl WindowEvent {
    pub fn from_tool_call(seq: usize, call: &ToolCall) -> Self {
        let usage = call.usage.unwrap_or_default();
        let result = match call.result {
            CallResult::Succeeded => "ok",
            CallResult::Errored => "error",
            CallResult::Unobserved => "unobserved",
        };
        Self {
            seq,
            session_id: call.session_id.clone(),
            ts_utc: call.ts_utc.clone(),
            action: call.action().to_string(),
            tool: call.tool.clone(),
            object: super::truncate_chars(&call.object(), 240),
            cwd: call.cwd.clone(),
            result: result.to_string(),
            duration_ms: call.duration_ms,
            input_tokens: usage.input,
            output_tokens: usage.output,
            cache_read_tokens: usage.cache_read,
            cache_creation_tokens: usage.cache_creation,
        }
    }

    pub fn is_error(&self) -> bool {
        self.result == "error"
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
    }
}

/// Bounded sliding window of recent transcript events for a single session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlidingWindow {
    pub session_id: String,
    pub prompt_summary: String,
    pub max_len: usize,
    pub total_events: usize,
    pub cumulative_usage: WindowTokenTotals,
    pub events: VecDeque<WindowEvent>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowTokenTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
}

impl WindowTokenTotals {
    pub fn add(&mut self, usage: TokenUsage) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cache_read = self.cache_read.saturating_add(usage.cache_read);
        self.cache_creation = self.cache_creation.saturating_add(usage.cache_creation);
    }

    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }
}

impl SlidingWindow {
    pub fn new(
        session_id: impl Into<String>,
        prompt_summary: impl Into<String>,
        max_len: usize,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            prompt_summary: super::truncate_chars(&prompt_summary.into(), 400),
            max_len: max_len.max(1),
            total_events: 0,
            cumulative_usage: WindowTokenTotals::default(),
            events: VecDeque::with_capacity(max_len.max(1)),
        }
    }

    pub fn push(&mut self, call: &ToolCall) {
        self.total_events += 1;
        if let Some(usage) = call.usage {
            self.cumulative_usage.add(usage);
        }
        let event = WindowEvent::from_tool_call(self.total_events, call);
        if self.events.len() >= self.max_len {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Counts non-usage tool actions (`session.edit` + `session.command`) in the window.
    pub fn action_count(&self) -> usize {
        self.events
            .iter()
            .filter(|e| e.action == "session.edit" || e.action == "session.command")
            .count()
    }

    /// Formats a compact, deterministic text summary suitable for a small local
    /// classifier model while keeping supervisor prompt tokens low.
    pub fn render_classifier_prompt(&self) -> String {
        let mut out = String::with_capacity(1024);
        out.push_str("Initial user task summary:\n");
        if self.prompt_summary.is_empty() {
            out.push_str("(none provided)\n");
        } else {
            out.push_str(&self.prompt_summary);
            out.push('\n');
        }
        out.push_str("\nRecent sliding transcript window (newest last):\n");
        for ev in &self.events {
            if ev.action == "session.usage" {
                out.push_str(&format!(
                    "#{} [{}] in={} out={} cache_r={}\n",
                    ev.seq, ev.action, ev.input_tokens, ev.output_tokens, ev.cache_read_tokens
                ));
            } else {
                out.push_str(&format!(
                    "#{} [{}] tool={} result={} target={}\n",
                    ev.seq, ev.action, ev.tool, ev.result, ev.object
                ));
            }
        }
        out
    }
}

/// Incremental JSONL tailer that feeds `crate::ingest::transcript::Reader` and
/// updates per-session [`SlidingWindow`]s.
pub struct TranscriptWindowTailer {
    path: PathBuf,
    offset: u64,
    reader: Reader,
    window_size: usize,
    default_prompt_summary: String,
    windows: BTreeMap<String, SlidingWindow>,
    skipped_lines: usize,
}

impl TranscriptWindowTailer {
    pub fn new(path: PathBuf, window_size: usize, prompt_summary: impl Into<String>) -> Self {
        let reader = Reader::for_path(&path);
        Self {
            path,
            offset: 0,
            reader,
            window_size: window_size.max(1),
            default_prompt_summary: prompt_summary.into(),
            windows: BTreeMap::new(),
            skipped_lines: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn skipped_lines(&self) -> usize {
        self.skipped_lines
    }

    pub fn windows(&self) -> &BTreeMap<String, SlidingWindow> {
        &self.windows
    }

    pub fn window(&self, session_id: &str) -> Option<&SlidingWindow> {
        self.windows.get(session_id)
    }

    /// Reads newly appended lines from disk, returning the session IDs that
    /// received at least one new `ToolCall` / `TokenUsage` event.
    pub fn poll_file(&mut self, flush_eof: bool) -> std::io::Result<Vec<String>> {
        let file = File::open(&self.path)?;
        let file_len = file.metadata()?.len();
        if file_len < self.offset {
            // File was truncated/rotated: reset safely.
            self.offset = 0;
            self.reader = Reader::for_path(&self.path);
        }
        let mut buf_reader = BufReader::new(file);
        buf_reader.seek(SeekFrom::Start(self.offset))?;

        let mut updated = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            let line_offset = self.offset;
            let bytes = buf_reader.read_line(&mut line)?;
            if bytes == 0 {
                break;
            }
            // Wait for complete newline unless flushing at EOF.
            if !flush_eof && !line.ends_with('\n') {
                break;
            }
            self.offset = self.offset.saturating_add(bytes as u64);
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            self.ingest_line(line_offset, trimmed, &mut updated);
        }

        if flush_eof {
            for call in self.reader.finish(true) {
                self.record_call(&call, &mut updated);
            }
        }
        Ok(updated)
    }

    /// Ingests an in-memory JSONL line (useful for offline replay and unit tests).
    pub fn ingest_line(&mut self, offset: u64, line: &str, updated_sessions: &mut Vec<String>) {
        self.reader.locate(offset, fnv1a_digest(line.as_bytes()));
        match self.reader.read(line) {
            LineOutcome::Calls(calls) => {
                for call in calls {
                    self.record_call(&call, updated_sessions);
                }
            }
            LineOutcome::NoCalls => {}
            LineOutcome::Unreadable => {
                self.skipped_lines += 1;
            }
        }
    }

    /// Flushes any held calls/usage from `transcript::Reader` (for end-of-stream replay).
    pub fn flush(&mut self, updated_sessions: &mut Vec<String>) {
        for call in self.reader.finish(true) {
            self.record_call(&call, updated_sessions);
        }
    }

    fn record_call(&mut self, call: &ToolCall, updated_sessions: &mut Vec<String>) {
        if call.session_id.is_empty() {
            return;
        }
        let window = self
            .windows
            .entry(call.session_id.clone())
            .or_insert_with(|| {
                SlidingWindow::new(
                    call.session_id.clone(),
                    self.default_prompt_summary.clone(),
                    self.window_size,
                )
            });
        window.push(call);
        if !updated_sessions.iter().any(|s| s == &call.session_id) {
            updated_sessions.push(call.session_id.clone());
        }
    }
}

fn fnv1a_digest(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
