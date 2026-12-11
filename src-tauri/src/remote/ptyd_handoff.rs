//! `waylode-ptyd` single-client takeover handoff (Opus R5).
//!
//! `waylode-ptyd` enforces strictly **one** connected app at a time
//! (`LinkState::current` in `terminal/host/server.rs`). Its `HANDOFF_GRACE`
//! (`250ms`) is a *post-FIN drain*, not a dual-client takeover window: if
//! Desktop sends `Request::Hello` before the daemon's connection has closed and
//! drained, `ptyd` refuses with `"Another Waylode window is connected to this
//! terminal host."`.
//!
//! Therefore the takeover sequence is:
//! 1. Desktop sends `TakeoverPtyd` to `wayloded --relay`.
//! 2. Daemon detaches (`DetachAll`, best-effort) and immediately shuts down &
//!    closes its `ptyd` Unix socket, returning [`TakeoverAck`].
//! 3. Desktop waits out the post-FIN drain (`HANDOFF_GRACE = 250ms` default)
//!    and runs bounded retry `Request::Hello` until `ptyd` accepts the new link.

use crate::remote::pty_gate::LossyPtyDiffBuffer;
#[cfg(unix)]
use crate::terminal::host::proto::{self, Envelope, Hello, HostFrame, Request, PROTOCOL};
#[cfg(unix)]
use crate::terminal::TranscriptRead;
#[cfg(unix)]
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
use std::num::NonZeroU16;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
use waylode_protocol::wire::{
    ControlPlaneEvent, PtyRowDiff, PtyScreenLine, PtyStyledSpan, MAX_PTY_FRAME_BYTES,
};

/// Mirrors `HANDOFF_GRACE` in `src-tauri/src/terminal/host/server.rs`.
pub const HANDOFF_GRACE: Duration = Duration::from_millis(250);

/// Maximum terminal viewport rows accepted from mobile clients.
pub const MAX_REMOTE_ROWS: u16 = 200;
/// Maximum terminal viewport columns accepted from mobile clients.
pub const MAX_REMOTE_COLS: u16 = 300;
/// Bounded in-memory scrollback lines retained per attached mobile session.
pub const MAX_REMOTE_SCROLLBACK_ROWS: usize = 500;
/// Maximum concurrent mobile-attached VT100 sessions in the host daemon.
pub const MAX_ATTACHED_REMOTE_SESSIONS: usize = 16;
/// Default lossy diff queue capacity per attached session.
pub const DEFAULT_REMOTE_DIFF_BUFFER_FRAMES: usize = 16;
/// Default scrollback page size for "Load earlier history".
pub const DEFAULT_HISTORY_PAGE_LINES: u16 = 40;
/// Maximum serialized JSON bytes for a PTY snapshot/diff plaintext payload,
/// leaving headroom for Noise IK 8-byte seq + 16-byte AEAD tag inside `MAX_PTY_FRAME_BYTES` (16 KiB).
pub const MAX_PTY_PLAINTEXT_BYTES: usize = MAX_PTY_FRAME_BYTES - 64;
/// Maximum transcript tail bytes fetched from `waylode-ptyd` on initial attach (64 KiB).
#[cfg(unix)]
const INITIAL_TRANSCRIPT_MAX_BYTES: usize = 64 * 1024;

fn clamp_viewport(rows: u16, cols: u16) -> (NonZeroU16, NonZeroU16) {
    let r = rows.clamp(1, MAX_REMOTE_ROWS);
    let c = cols.clamp(1, MAX_REMOTE_COLS);
    (
        NonZeroU16::new(r).expect("clamped >= 1"),
        NonZeroU16::new(c).expect("clamped >= 1"),
    )
}

fn format_vt100_color(color: vt100::Color) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(idx) => Some(format!("ansi:{idx}")),
        vt100::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

fn render_screen_row(screen: &vt100::Screen, row: u16, cols: u16) -> PtyScreenLine {
    let mut spans: Vec<PtyStyledSpan> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let text = cell.contents();
        let ch = if text.is_empty() { " " } else { text };
        let fg = format_vt100_color(cell.fgcolor());
        let bg = format_vt100_color(cell.bgcolor());
        let bold = cell.bold();
        let italic = cell.italic();
        let underline = cell.underline();
        let inverse = cell.inverse();

        if let Some(last) = spans.last_mut() {
            if last.fg == fg
                && last.bg == bg
                && last.bold == bold
                && last.italic == italic
                && last.underline == underline
                && last.inverse == inverse
            {
                last.text.push_str(ch);
                continue;
            }
        }
        spans.push(PtyStyledSpan {
            text: ch.to_string(),
            fg,
            bg,
            bold,
            italic,
            underline,
            inverse,
        });
    }

    // Trim trailing unstyled spaces to keep snapshots compact.
    while let Some(last) = spans.last_mut() {
        let is_plain = last.fg.is_none()
            && last.bg.is_none()
            && !last.bold
            && !last.italic
            && !last.underline
            && !last.inverse;
        if is_plain {
            let trimmed_len = last.text.trim_end_matches(' ').len();
            if trimmed_len == 0 {
                spans.pop();
                continue;
            }
            last.text.truncate(trimmed_len);
        }
        break;
    }

    PtyScreenLine { spans }
}

fn strip_line_styling(line: &PtyScreenLine) -> PtyScreenLine {
    let mut text = String::new();
    for span in &line.spans {
        text.push_str(&span.text);
    }
    if text.is_empty() {
        PtyScreenLine { spans: Vec::new() }
    } else {
        PtyScreenLine {
            spans: vec![PtyStyledSpan {
                text,
                fg: None,
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                inverse: false,
            }],
        }
    }
}

/// Bounded headless VT100 terminal screen emulator maintained on the host per
/// attached mobile session.
pub struct RemotePtyEmulator {
    session_key: String,
    parser: vt100::Parser,
    snapshot_seq: u64,
    diff_seq: u64,
    last_lines: Vec<PtyScreenLine>,
    last_cursor: (u16, u16, bool),
}

impl RemotePtyEmulator {
    pub fn new(session_key: impl Into<String>, rows: u16, cols: u16) -> Self {
        let (r, c) = clamp_viewport(rows, cols);
        Self {
            session_key: session_key.into(),
            parser: vt100::Parser::new(r, c, MAX_REMOTE_SCROLLBACK_ROWS),
            snapshot_seq: 0,
            diff_seq: 0,
            last_lines: Vec::new(),
            last_cursor: (0, 0, true),
        }
    }

    pub fn size(&self) -> (u16, u16) {
        let (r, c) = self.parser.screen().size();
        (r.get(), c.get())
    }

    pub fn scrollback_len(&self) -> usize {
        self.parser.screen().scrollback_len()
    }

    pub fn process(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.process(bytes);
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (r, c) = clamp_viewport(rows, cols);
        self.parser.screen_mut().set_size(r, c);
    }

    fn render_viewport(&self) -> (u16, u16, u16, u16, bool, Vec<PtyScreenLine>) {
        let screen = self.parser.screen();
        let (r_nz, c_nz) = screen.size();
        let rows = r_nz.get();
        let cols = c_nz.get();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let cursor_visible = !screen.hide_cursor();
        let mut lines = Vec::with_capacity(usize::from(rows));
        for row in 0..rows {
            lines.push(render_screen_row(screen, row, cols));
        }
        (rows, cols, cursor_row, cursor_col, cursor_visible, lines)
    }

    /// Extracts up to `limit` scrollback lines ending `offset` lines above the live viewport,
    /// returned oldest-first, along with `(total_history_lines, has_more_history)`.
    fn render_history_page(&self, offset: u32, limit: u16) -> (Vec<PtyScreenLine>, u32, bool) {
        let mut screen = self.parser.screen().clone();
        let sb_len = screen.scrollback_len();
        let total = sb_len as u32;
        if sb_len == 0 || limit == 0 || offset as usize >= sb_len {
            return (Vec::new(), total, false);
        }
        let (r_nz, c_nz) = screen.size();
        let viewport_rows = usize::from(r_nz.get());
        let cols = c_nz.get();

        // Scrollback rows are indexed 0..sb_len from oldest (0) to newest (sb_len - 1).
        let end_exclusive = sb_len.saturating_sub(offset as usize);
        let start = end_exclusive.saturating_sub(usize::from(limit));
        let mut out = Vec::with_capacity(end_exclusive - start);

        let mut cur = start;
        while cur < end_exclusive {
            let sb_offset = sb_len - cur;
            screen.set_scrollback(sb_offset);
            let available = viewport_rows.min(end_exclusive - cur);
            for r in 0..available {
                out.push(render_screen_row(&screen, r as u16, cols));
            }
            cur += available;
        }
        let has_more = start > 0;
        (out, total, has_more)
    }

    /// Renders a bounded [`ControlPlaneEvent::PtyScreenSnapshot`] guaranteed to
    /// serialize within [`MAX_PTY_PLAINTEXT_BYTES`] (`<= MAX_PTY_FRAME_BYTES` after Noise AEAD).
    pub fn render_snapshot(
        &mut self,
        history_offset: Option<u32>,
        history_limit: Option<u16>,
    ) -> ControlPlaneEvent {
        let (rows, cols, cursor_row, cursor_col, cursor_visible, lines) = self.render_viewport();
        let total_history_lines = self.parser.screen().scrollback_len() as u32;
        let history_only = history_offset.is_some_and(|off| off > 0);
        let req_limit = history_limit.unwrap_or(if history_only {
            DEFAULT_HISTORY_PAGE_LINES
        } else {
            0
        });
        let (mut history_lines, _, mut has_more_history) = if req_limit > 0 {
            self.render_history_page(history_offset.unwrap_or(0), req_limit)
        } else {
            (Vec::new(), total_history_lines, total_history_lines > 0)
        };

        if !history_only {
            self.snapshot_seq += 1;
            self.diff_seq = 0;
            self.last_lines = lines.clone();
            self.last_cursor = (cursor_row, cursor_col, cursor_visible);
        }

        let mut visible_lines = if history_only { Vec::new() } else { lines };

        let build_event = |vis: &[PtyScreenLine], hist: &[PtyScreenLine], more: bool| {
            ControlPlaneEvent::PtyScreenSnapshot {
                session_key: self.session_key.clone(),
                snapshot_seq: self.snapshot_seq,
                rows,
                cols,
                cursor_row,
                cursor_col,
                cursor_visible,
                lines: vis.to_vec(),
                history_lines: hist.to_vec(),
                total_history_lines,
                has_more_history: more,
                history_only,
            }
        };

        let mut event = build_event(&visible_lines, &history_lines, has_more_history);
        // Paginate history first if serialized JSON exceeds MAX_PTY_PLAINTEXT_BYTES.
        while serde_json::to_vec(&event)
            .map(|b| b.len() > MAX_PTY_PLAINTEXT_BYTES)
            .unwrap_or(true)
            && !history_lines.is_empty()
        {
            history_lines.remove(0);
            has_more_history = true;
            event = build_event(&visible_lines, &history_lines, has_more_history);
        }

        // If live viewport still exceeds budget (e.g. dense RGB styling), strip styling first.
        if serde_json::to_vec(&event)
            .map(|b| b.len() > MAX_PTY_PLAINTEXT_BYTES)
            .unwrap_or(true)
        {
            visible_lines = visible_lines.iter().map(strip_line_styling).collect();
            event = build_event(&visible_lines, &history_lines, has_more_history);
        }

        // Final safety bound: trim oldest top rows if still over budget.
        while serde_json::to_vec(&event)
            .map(|b| b.len() > MAX_PTY_PLAINTEXT_BYTES)
            .unwrap_or(true)
            && visible_lines.len() > 1
        {
            visible_lines.remove(0);
            event = build_event(&visible_lines, &history_lines, has_more_history);
        }

        event
    }

    /// Processes raw PTY output bytes and produces a minimal [`ControlPlaneEvent::PtyScreenDiff`]
    /// (or falls back to a bounded `PtyScreenSnapshot` if the diff exceeds `MAX_PTY_PLAINTEXT_BYTES`).
    pub fn process_and_diff(
        &mut self,
        bytes: &[u8],
        dropped_diffs: u64,
    ) -> Option<ControlPlaneEvent> {
        self.process(bytes);
        let (_, _, cursor_row, cursor_col, cursor_visible, lines) = self.render_viewport();
        let cursor_tuple = (cursor_row, cursor_col, cursor_visible);

        if self.snapshot_seq == 0 || self.last_lines.len() != lines.len() {
            return Some(self.render_snapshot(None, None));
        }

        let mut changed_rows = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if self.last_lines.get(idx) != Some(line) {
                changed_rows.push(PtyRowDiff {
                    row: idx as u16,
                    line: line.clone(),
                });
            }
        }

        if changed_rows.is_empty() && cursor_tuple == self.last_cursor {
            return None;
        }

        self.last_lines = lines;
        self.last_cursor = cursor_tuple;
        self.diff_seq += 1;

        let diff = ControlPlaneEvent::PtyScreenDiff {
            session_key: self.session_key.clone(),
            base_snapshot_seq: self.snapshot_seq,
            diff_seq: self.diff_seq,
            cursor_row,
            cursor_col,
            cursor_visible,
            changed_rows,
            dropped_diffs,
        };

        if serde_json::to_vec(&diff)
            .map(|b| b.len() <= MAX_PTY_PLAINTEXT_BYTES)
            .unwrap_or(false)
        {
            Some(diff)
        } else {
            Some(self.render_snapshot(None, None))
        }
    }
}

/// Default bounded retry policy for Desktop `Request::Hello` after `TakeoverPtyd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffRetryPolicy {
    /// Delay after daemon closes its socket to let `ptyd` drain FIN before
    /// the first `Hello` attempt. Default is [`HANDOFF_GRACE`] (`250ms`).
    pub post_fin_drain: Duration,
    /// Pause between retries when `ptyd` replies that the prior link is still
    /// draining.
    pub retry_interval: Duration,
    /// Maximum number of `Hello` attempts.
    pub max_attempts: usize,
    /// Hard wall-clock ceiling for the entire takeover + `Hello` sequence.
    pub total_deadline: Duration,
    /// Per-attempt socket read/write timeout.
    pub io_timeout: Duration,
}

impl Default for HandoffRetryPolicy {
    fn default() -> Self {
        Self {
            post_fin_drain: HANDOFF_GRACE,
            retry_interval: Duration::from_millis(50),
            max_attempts: 20,
            total_deadline: Duration::from_secs(3),
            io_timeout: Duration::from_secs(2),
        }
    }
}

/// Control-plane message sent by Desktop to ask `wayloded --relay` to release
/// its `waylode-ptyd` socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverPtydRequest {
    pub desktop_pid: u32,
}

/// Daemon's acknowledgement that it has detached and closed its `ptyd` socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverAck {
    pub released_prior_link: bool,
    pub handoff_grace_ms: u64,
    pub detach_warning: Option<String>,
}

/// Daemon-side holder of the single `waylode-ptyd` link when Desktop is closed.
#[derive(Default)]
pub struct PtydHandoffCoordinator {
    state: Arc<Mutex<DaemonPtydState>>,
}

#[derive(Default)]
struct DaemonPtydState {
    desktop_active: bool,
    #[cfg(unix)]
    link: Option<UnixStream>,
    #[cfg(unix)]
    next_id: u64,
    attached_sessions: HashMap<String, RemotePtyEmulator>,
    diff_buffers: HashMap<String, LossyPtyDiffBuffer>,
}

#[cfg(unix)]
fn send_ptyd_request(
    stream: &mut UnixStream,
    id: u64,
    request: Request,
    payload: &[u8],
    attached_sessions: &mut HashMap<String, RemotePtyEmulator>,
    diff_buffers: &mut HashMap<String, LossyPtyDiffBuffer>,
) -> Result<Option<serde_json::Value>, String> {
    let envelope = Envelope { id, request };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    proto::write_frame(stream, &envelope, payload)
        .map_err(|e| format!("write ptyd request {id}: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    loop {
        let Some((header, frame_payload)) =
            proto::read_frame(&mut reader).map_err(|e| format!("read ptyd frame: {e}"))?
        else {
            return Err("unexpected EOF while awaiting ptyd reply".into());
        };
        let frame: HostFrame =
            proto::decode(&header).map_err(|e| format!("decode ptyd frame: {e}"))?;
        match frame {
            HostFrame::Reply {
                id: reply_id,
                ok,
                error,
            } if reply_id == id => {
                let _ = stream.set_read_timeout(None);
                return match error {
                    Some(reason) => Err(reason),
                    None => Ok(ok),
                };
            }
            HostFrame::Output { session } => {
                if let Some(emu) = attached_sessions.get_mut(&session) {
                    let buf = diff_buffers.entry(session.clone()).or_insert_with(|| {
                        LossyPtyDiffBuffer::new(DEFAULT_REMOTE_DIFF_BUFFER_FRAMES)
                    });
                    let dropped = buf.dropped_diffs();
                    if let Some(evt) = emu.process_and_diff(&frame_payload, dropped) {
                        buf.push(evt);
                    }
                }
            }
            _ => {}
        }
    }
}

impl PtydHandoffCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_desktop_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .desktop_active
    }

    pub fn attached_session_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attached_sessions
            .len()
    }

    #[cfg(unix)]
    pub fn holds_ptyd_link(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .link
            .is_some()
    }

    /// Marks Desktop as disconnected so the daemon may attach to `ptyd` to keep
    /// sessions alive past `ptyd`'s 30s idle exit and stream read-only PTY data.
    pub fn on_desktop_disconnected(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.desktop_active = false;
    }

    /// Connects the daemon to `ptyd-v<P>.sock` and performs `Request::Hello`.
    /// Refuses if Desktop currently owns `ptyd`.
    #[cfg(unix)]
    pub fn daemon_attach_ptyd(
        &self,
        socket_path: &Path,
        build_version: &str,
        timeout: Duration,
    ) -> Result<Hello, String> {
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.desktop_active {
                return Err("desktop currently owns waylode-ptyd; daemon will not compete".into());
            }
            if guard.link.is_some() {
                return Err("daemon already holds a waylode-ptyd link".into());
            }
        }

        let (stream, hello) = connect_and_hello_once(socket_path, build_version, timeout)?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            // Desktop arrived while we were handshaking — release immediately!
            let _ = stream.shutdown(Shutdown::Both);
            return Err("desktop took over waylode-ptyd while daemon was attaching".into());
        }
        guard.link = Some(stream);
        guard.next_id = 2;
        Ok(hello)
    }

    /// Attaches a mobile viewport to `session_key` (or serves a scrollback history page
    /// when `history_offset` is requested on an already-attached session).
    ///
    /// When the daemon holds a `waylode-ptyd` link, fetches the redacted transcript tail
    /// via `Request::Transcript` and attaches via `Request::Attach`.
    pub fn attach_session(
        &self,
        session_key: &str,
        rows: u16,
        cols: u16,
        history_offset: Option<u32>,
        history_limit: Option<u16>,
    ) -> Result<ControlPlaneEvent, String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            return Err("desktop currently owns waylode-ptyd; remote attach refused".into());
        }

        let is_history_page = history_offset.is_some_and(|off| off > 0);
        if is_history_page {
            if let Some(emu) = guard.attached_sessions.get_mut(session_key) {
                return Ok(emu.render_snapshot(history_offset, history_limit));
            }
        }

        let already_attached = guard.attached_sessions.contains_key(session_key);
        if !already_attached && guard.attached_sessions.len() >= MAX_ATTACHED_REMOTE_SESSIONS {
            return Err(format!(
                "maximum attached remote PTY sessions ({MAX_ATTACHED_REMOTE_SESSIONS}) reached"
            ));
        }

        let (clamped_rows, clamped_cols) = clamp_viewport(rows, cols);
        let r = clamped_rows.get();
        let c = clamped_cols.get();

        let mut transcript_bytes: Option<Vec<u8>> = None;
        #[cfg(unix)]
        if let Some(mut stream) = guard.link.take() {
            let DaemonPtydState {
                ref mut next_id,
                ref mut attached_sessions,
                ref mut diff_buffers,
                ..
            } = *guard;

            if !already_attached {
                let tx_id = (*next_id).max(2);
                *next_id = tx_id + 1;
                if let Ok(Some(val)) = send_ptyd_request(
                    &mut stream,
                    tx_id,
                    Request::Transcript {
                        session: session_key.to_string(),
                        max_bytes: INITIAL_TRANSCRIPT_MAX_BYTES,
                        redact: true,
                        run_id: None,
                    },
                    &[],
                    attached_sessions,
                    diff_buffers,
                ) {
                    if let Ok(TranscriptRead::Found(tail)) =
                        serde_json::from_value::<TranscriptRead>(val)
                    {
                        if let Ok(decoded) =
                            base64::engine::general_purpose::STANDARD.decode(tail.data_b64.trim())
                        {
                            transcript_bytes = Some(decoded);
                        }
                    }
                }
            }

            let attach_id = (*next_id).max(2);
            *next_id = attach_id + 1;
            let attach_res = send_ptyd_request(
                &mut stream,
                attach_id,
                Request::Attach {
                    session: session_key.to_string(),
                    rows: r,
                    cols: c,
                },
                &[],
                attached_sessions,
                diff_buffers,
            );
            guard.link = Some(stream);
            attach_res?;
        }

        let emu = guard
            .attached_sessions
            .entry(session_key.to_string())
            .or_insert_with(|| RemotePtyEmulator::new(session_key, r, c));
        if already_attached {
            emu.resize(r, c);
        } else if let Some(bytes) = transcript_bytes {
            emu.process(&bytes);
        }
        let snapshot = emu.render_snapshot(history_offset, history_limit);
        guard
            .diff_buffers
            .entry(session_key.to_string())
            .or_insert_with(|| LossyPtyDiffBuffer::new(DEFAULT_REMOTE_DIFF_BUFFER_FRAMES))
            .clear();
        Ok(snapshot)
    }

    /// Detaches a mobile session and immediately tears down its bounded VT100
    /// emulator and lossy diff buffer in memory.
    pub fn detach_session(&self, session_key: &str) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = guard.attached_sessions.remove(session_key).is_some();
        guard.diff_buffers.remove(session_key);

        #[cfg(unix)]
        if let Some(mut stream) = guard.link.take() {
            let DaemonPtydState {
                ref mut next_id,
                ref mut attached_sessions,
                ref mut diff_buffers,
                ..
            } = *guard;
            let detach_id = (*next_id).max(2);
            *next_id = detach_id + 1;
            let _ = send_ptyd_request(
                &mut stream,
                detach_id,
                Request::Detach {
                    session: session_key.to_string(),
                },
                &[],
                attached_sessions,
                diff_buffers,
            );
            guard.link = Some(stream);
        }
        removed
    }

    /// Resizes an attached mobile session via `Request::Resize` and returns a
    /// fresh authoritative [`ControlPlaneEvent::PtyScreenSnapshot`].
    pub fn resize_session(
        &self,
        session_key: &str,
        rows: u16,
        cols: u16,
    ) -> Result<ControlPlaneEvent, String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            return Err("desktop currently owns waylode-ptyd; remote resize refused".into());
        }
        let (clamped_rows, clamped_cols) = clamp_viewport(rows, cols);
        let r = clamped_rows.get();
        let c = clamped_cols.get();

        #[cfg(unix)]
        if let Some(mut stream) = guard.link.take() {
            let DaemonPtydState {
                ref mut next_id,
                ref mut attached_sessions,
                ref mut diff_buffers,
                ..
            } = *guard;
            let resize_id = (*next_id).max(2);
            *next_id = resize_id + 1;
            let res = send_ptyd_request(
                &mut stream,
                resize_id,
                Request::Resize {
                    session: session_key.to_string(),
                    rows: r,
                    cols: c,
                },
                &[],
                attached_sessions,
                diff_buffers,
            );
            guard.link = Some(stream);
            res?;
        }

        let emu = guard
            .attached_sessions
            .get_mut(session_key)
            .ok_or_else(|| format!("session '{session_key}' is not attached"))?;
        emu.resize(r, c);
        Ok(emu.render_snapshot(None, None))
    }

    /// Writes already-authorized input bytes to `waylode-ptyd` via `Request::Write`.
    /// Callers MUST have already passed `PtyInputGate::authorize_input`!
    #[cfg(unix)]
    pub fn write_session_input(&self, session_key: &str, bytes: &[u8]) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            return Err("desktop currently owns waylode-ptyd; remote write refused".into());
        }
        let Some(mut stream) = guard.link.take() else {
            return Err("daemon does not hold a waylode-ptyd link".into());
        };
        let DaemonPtydState {
            ref mut next_id,
            ref mut attached_sessions,
            ref mut diff_buffers,
            ..
        } = *guard;
        let write_id = (*next_id).max(2);
        *next_id = write_id + 1;
        let res = send_ptyd_request(
            &mut stream,
            write_id,
            Request::Write {
                session: session_key.to_string(),
            },
            bytes,
            attached_sessions,
            diff_buffers,
        );
        guard.link = Some(stream);
        res.map(|_| ())
    }

    /// Feeds raw PTY output bytes into the session's headless VT100 emulator
    /// and pushes the resulting diff/snapshot into its lossy backpressure buffer.
    pub fn ingest_output_chunk(
        &self,
        session_key: &str,
        bytes: &[u8],
    ) -> Option<ControlPlaneEvent> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let DaemonPtydState {
            ref mut attached_sessions,
            ref mut diff_buffers,
            ..
        } = *guard;
        let emu = attached_sessions.get_mut(session_key)?;
        let buf = diff_buffers
            .entry(session_key.to_string())
            .or_insert_with(|| LossyPtyDiffBuffer::new(DEFAULT_REMOTE_DIFF_BUFFER_FRAMES));
        let dropped = buf.dropped_diffs();
        let event = emu.process_and_diff(bytes, dropped)?;
        buf.push(event.clone());
        Some(event)
    }

    /// Pops the next queued screen snapshot or diff frame for `session_key`.
    pub fn pop_pending_frame(&self, session_key: &str) -> Option<ControlPlaneEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .diff_buffers
            .get_mut(session_key)
            .and_then(LossyPtyDiffBuffer::pop)
    }

    /// Handles `TakeoverPtyd` from Desktop:
    /// 1. Marks Desktop as active so daemon will not reconnect.
    /// 2. Immediately tears down all host-side VT100 emulators and diff buffers.
    /// 3. Best-effort sends `Request::DetachAll` on the daemon's `ptyd` socket.
    /// 4. Immediately calls `shutdown(Shutdown::Both)` and drops the socket so
    ///    `ptyd` observes FIN right away and begins its post-FIN drain.
    #[cfg(unix)]
    pub fn handle_takeover(&self, _req: TakeoverPtydRequest) -> TakeoverAck {
        let (prior, detach_id) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.desktop_active = true;
            guard.attached_sessions.clear();
            guard.diff_buffers.clear();
            let id = guard.next_id.max(2);
            guard.next_id = id + 1;
            (guard.link.take(), id)
        };

        let mut detach_warning = None;
        let released_prior_link = if let Some(mut stream) = prior {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
            let envelope = Envelope {
                id: detach_id,
                request: Request::DetachAll,
            };
            if let Err(err) = proto::write_frame(&mut stream, &envelope, &[]) {
                detach_warning = Some(format!("best-effort DetachAll write failed: {err}"));
            }
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);
            true
        } else {
            false
        };

        TakeoverAck {
            released_prior_link,
            handoff_grace_ms: HANDOFF_GRACE.as_millis() as u64,
            detach_warning,
        }
    }
}

/// Successful result of Desktop taking over `waylode-ptyd` from the daemon.
#[cfg(unix)]
#[derive(Debug)]
pub struct TakeoverConnectResult {
    pub stream: UnixStream,
    pub hello: Hello,
    /// Number of `Hello` attempts needed (1 = first try succeeded; >1 = retried
    /// through a post-FIN drain race).
    pub attempts: usize,
    pub elapsed: Duration,
}

/// Executes the full Opus R5 Desktop takeover sequence:
/// 1. Invokes `request_takeover` (`TakeoverPtyd` over `control-plane.sock` or
///    in-process coordinator) so the daemon detaches and closes its `ptyd` link.
/// 2. Waits `policy.post_fin_drain` (default `HANDOFF_GRACE = 250ms`) for
///    `ptyd` to finish its post-FIN drain.
/// 3. Runs bounded retry `Request::Hello` against `socket_path`, retrying any
///    `"Another Waylode window is connected"` (older hosts: `GitPulse`) / drain-window refusal until
///    accepted or limits expire.
#[cfg(unix)]
pub fn desktop_takeover_and_connect(
    socket_path: &Path,
    build_version: &str,
    policy: HandoffRetryPolicy,
    request_takeover: impl FnOnce() -> Result<TakeoverAck, String>,
) -> Result<TakeoverConnectResult, String> {
    let started = Instant::now();
    let ack = request_takeover()?;

    if ack.released_prior_link && !policy.post_fin_drain.is_zero() {
        std::thread::sleep(policy.post_fin_drain);
    }

    let deadline = started + policy.total_deadline;
    let max_attempts = policy.max_attempts.max(1);
    let mut last_error = String::new();

    for attempt in 1..=max_attempts {
        match connect_and_hello_once(socket_path, build_version, policy.io_timeout) {
            Ok((stream, hello)) => {
                return Ok(TakeoverConnectResult {
                    stream,
                    hello,
                    attempts: attempt,
                    elapsed: started.elapsed(),
                });
            }
            Err(err) => {
                let retryable = is_drain_race_error(&err);
                last_error = err;
                if !retryable || attempt == max_attempts || Instant::now() >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(policy.retry_interval.min(remaining));
            }
        }
    }

    Err(format!(
        "desktop ptyd takeover failed after bounded retries ({last_error})"
    ))
}

/// Returns true when a `Hello` failure reflects the `ptyd` post-FIN drain race
/// rather than a permanent protocol mismatch or missing socket.
pub fn is_drain_race_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("another waylode window is connected")
        || lower.contains("another gitpulse window is connected")
        || lower.contains("already connected")
        || lower.contains("unexpected eof")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
}

/// Connects to `socket_path`, sends `Request::Hello`, and validates the reply.
#[cfg(unix)]
pub fn connect_and_hello_once(
    socket_path: &Path,
    build_version: &str,
    timeout: Duration,
) -> Result<(UnixStream, Hello), String> {
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("connect {}: {e}", socket_path.display()))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let envelope = Envelope {
        id: 1,
        request: Request::Hello {
            protocol: PROTOCOL,
            build: build_version.to_string(),
        },
    };
    proto::write_frame(&mut stream, &envelope, &[])
        .map_err(|e| format!("write hello frame: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    let Some((header, _payload)) =
        proto::read_frame(&mut reader).map_err(|e| format!("read hello reply: {e}"))?
    else {
        return Err("unexpected EOF while awaiting ptyd hello reply".into());
    };
    let frame: HostFrame =
        proto::decode(&header).map_err(|e| format!("decode hello reply: {e}"))?;
    match frame {
        HostFrame::Reply {
            id: 1,
            ok: Some(val),
            error: None,
        } => {
            let hello: Hello =
                serde_json::from_value(val).map_err(|e| format!("parse Hello payload: {e}"))?;
            if hello.protocol != PROTOCOL {
                return Err(format!(
                    "ptyd protocol mismatch: expected {PROTOCOL}, got {}",
                    hello.protocol
                ));
            }
            let _ = stream.set_read_timeout(None);
            Ok((stream, hello))
        }
        HostFrame::Reply {
            error: Some(reason),
            ..
        } => Err(reason),
        other => Err(format!("unexpected ptyd frame during hello: {other:?}")),
    }
}
