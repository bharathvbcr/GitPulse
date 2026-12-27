// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! PTY query reply forwarding (DSR, DA1/DA2, OSC 10/11/12 color, CSI 14t/16t/18t size)
//! and `OSC 7700` frame-probe handling compatible with `scripts/tui-redraw-bench.mjs`.
//!
//! Because `waylode_vt::VtCore` intentionally drops reply-producing events in its
//! headless listener, `ReplyScanner` scans incoming PTY output incrementally and
//! splits chunks at query boundaries so `VtCore` processes every byte preceding a
//! query before the reply is formatted (guaranteeing accurate `ESC[6n` cursor
//! coordinates even when cursor-movement and DSR arrive in the same read).

use std::time::Instant;

/// Private OSC number used by `scripts/tui-redraw-bench.mjs` and `src/lib/diagnostics/frameProbe.ts`.
pub const FRAME_PROBE_OSC: u16 = 7700;

/// Maximum intervals retained by a single frame-probe recording (120 s at 240 Hz).
const MAX_PROBE_INTERVALS: usize = 28_800;

/// Intervals longer than `DROPPED_FACTOR * period_ms` count as dropped frames.
const DROPPED_FACTOR: f64 = 1.5;

/// Summary produced by [`FrameProbe::stop`], matching `src/lib/diagnostics/frameProbe.ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameStats {
    pub intervals: usize,
    pub dropped: usize,
    pub fraction: f64,
    pub period_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub recorded_ms: f64,
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((q * sorted.len() as f64).floor() as usize).min(sorted.len() - 1);
    sorted[idx]
}

/// Computes `FrameStats` from a slice of frame-to-frame intervals in milliseconds.
pub fn compute_frame_stats(intervals: &[f64], period_override: Option<f64>) -> Option<FrameStats> {
    if intervals.is_empty() {
        return None;
    }
    let mut sorted = intervals.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p50 = quantile(&sorted, 0.5);
    let p95 = quantile(&sorted, 0.95);
    let period = period_override
        .filter(|p| p.is_finite() && *p > 0.0)
        .unwrap_or(p50);
    let dropped = intervals
        .iter()
        .filter(|&&iv| iv > DROPPED_FACTOR * period)
        .count();
    let recorded_ms: f64 = intervals.iter().sum();
    Some(FrameStats {
        intervals: intervals.len(),
        dropped,
        fraction: dropped as f64 / intervals.len() as f64,
        period_ms: period,
        p50_ms: p50,
        p95_ms: p95,
        recorded_ms,
    })
}

/// Stateful `OSC 7700` frame-pacing probe.
#[derive(Debug, Default)]
pub struct FrameProbe {
    running: bool,
    period_override: Option<f64>,
    last_paint_at: Option<Instant>,
    intervals: Vec<f64>,
}

impl FrameProbe {
    pub fn start(&mut self, period_ms: Option<f64>) {
        self.running = true;
        self.period_override = period_ms.filter(|p| p.is_finite() && *p > 0.0);
        self.last_paint_at = None;
        self.intervals.clear();
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Records a single frame interval (in ms) while the probe is active.
    pub fn record_frame_ms(&mut self, interval_ms: f64) {
        if self.running
            && interval_ms.is_finite()
            && interval_ms >= 0.0
            && self.intervals.len() < MAX_PROBE_INTERVALS
        {
            self.intervals.push(interval_ms);
        }
    }

    /// Records a live GPU paint boundary timestamp while the probe is active.
    ///
    /// The first paint after `start()` establishes the baseline timestamp
    /// (matching `src/lib/diagnostics/frameProbe.ts`) so idle time prior to
    /// `frames-start` is never counted as a dropped frame.
    pub fn record_paint_at(&mut self, now: Instant) {
        if !self.running {
            return;
        }
        if let Some(prev) = self.last_paint_at.replace(now) {
            let interval_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
            self.record_frame_ms(interval_ms);
        }
    }

    /// Stops recording and returns the summary, or `None` if no frames were recorded.
    pub fn stop(&mut self) -> Option<FrameStats> {
        self.running = false;
        self.last_paint_at = None;
        compute_frame_stats(&self.intervals, self.period_override)
    }

    /// Handles one `OSC 7700` payload (the substring after `7700;`).
    /// Returns the reply sequence to write back to the PTY, if any.
    pub fn handle_command(&mut self, payload: &str) -> Option<Vec<u8>> {
        let mut parts = payload.split(';');
        let command = parts.next()?;
        match command {
            "frames-start" => {
                let period = parts
                    .find_map(|field| field.strip_prefix("period="))
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|p| p.is_finite() && *p > 0.0);
                self.start(period);
                None
            }
            "frames-stop" => {
                let body = match self.stop() {
                    Some(stats) => format!(
                        "n={};dropped={};fraction={:.4};period={:.2};p50={:.2};p95={:.2};ms={:.0}",
                        stats.intervals,
                        stats.dropped,
                        stats.fraction,
                        stats.period_ms,
                        stats.p50_ms,
                        stats.p95_ms,
                        stats.recorded_ms,
                    ),
                    None => "n=0".to_owned(),
                };
                Some(format!("\x1b]{FRAME_PROBE_OSC};frames;{body}\x07").into_bytes())
            }
            _ => None,
        }
    }
}

/// Terminal geometry & palette snapshot used to answer queries accurately.
#[derive(Debug, Clone, Copy)]
pub struct QueryContext {
    /// 1-based cursor row.
    pub cursor_row_1based: usize,
    /// 1-based cursor column.
    pub cursor_col_1based: usize,
    /// Viewport rows in cells.
    pub rows: usize,
    /// Viewport columns in cells.
    pub cols: usize,
    /// Cell width in pixels (measured floating-point monospace advance).
    pub cell_width_px: f32,
    /// Cell height in pixels (measured floating-point monospace line height).
    pub cell_height_px: f32,
    /// Foreground RGB (8-bit per channel) for OSC 10 `?`.
    pub fg_rgb: (u8, u8, u8),
    /// Background RGB (8-bit per channel) for OSC 11 `?`.
    pub bg_rgb: (u8, u8, u8),
    /// Cursor RGB (8-bit per channel) for OSC 12 `?`.
    pub cursor_rgb: (u8, u8, u8),
    /// Whether DEC Private Mode 2027 (Unicode grapheme clustering) is currently active.
    pub mode_2027: bool,
}

impl Default for QueryContext {
    fn default() -> Self {
        Self {
            cursor_row_1based: 1,
            cursor_col_1based: 1,
            rows: 24,
            cols: 80,
            cell_width_px: 8.0,
            cell_height_px: 16.0,
            fg_rgb: (0xe6, 0xed, 0xf3),
            bg_rgb: (0x0d, 0x11, 0x17),
            cursor_rgb: (0x58, 0xa6, 0xff),
            mode_2027: true,
        }
    }
}

/// A parsed terminal query detected in the PTY output stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalQuery {
    /// `CSI 5 n` -> `CSI 0 n` (device status OK).
    DeviceStatus,
    /// `CSI 6 n` -> `CSI <row>;<col> R` (cursor position report).
    CursorPosition,
    /// `CSI c` or `CSI 0 c` -> primary device attributes.
    PrimaryDeviceAttributes,
    /// `CSI > c` or `CSI > 0 c` -> secondary device attributes.
    SecondaryDeviceAttributes,
    /// `OSC 10/11/12 ; ? BEL/ST` -> foreground/background/cursor color report.
    ColorQuery(u8),
    /// `CSI 14 t` -> text area size in pixels (`CSI 4 ; <h> ; <w> t`).
    TextAreaPixels,
    /// `CSI 16 t` -> cell size in pixels (`CSI 6 ; <h> ; <w> t`).
    CellSizePixels,
    /// `CSI 18 t` -> text area size in cells (`CSI 8 ; <rows> ; <cols> t`).
    TextAreaCells,
    /// `OSC 7700 ; <payload> BEL/ST` -> Waylode frame-pacing probe command.
    FrameProbe(String),
    /// `CSI ? <mode> $ p` -> `DECRPM` private mode report (`CSI ? <mode> ; <state> $ y`).
    DecrqmPrivateMode(u16),
}

impl TerminalQuery {
    /// Formats the PTY reply bytes for this query using `ctx` and `probe`.
    pub fn format_reply(&self, ctx: &QueryContext, probe: &mut FrameProbe) -> Option<Vec<u8>> {
        match self {
            TerminalQuery::DeviceStatus => Some(b"\x1b[0n".to_vec()),
            TerminalQuery::CursorPosition => Some(
                format!("\x1b[{};{}R", ctx.cursor_row_1based, ctx.cursor_col_1based).into_bytes(),
            ),
            TerminalQuery::PrimaryDeviceAttributes => Some(b"\x1b[?62;22c".to_vec()),
            TerminalQuery::SecondaryDeviceAttributes => Some(b"\x1b[>0;10;1c".to_vec()),
            TerminalQuery::ColorQuery(code) => {
                let (r, g, b) = match code {
                    10 => ctx.fg_rgb,
                    11 => ctx.bg_rgb,
                    12 => ctx.cursor_rgb,
                    _ => return None,
                };
                Some(
                    format!("\x1b]{code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\")
                        .into_bytes(),
                )
            }
            TerminalQuery::TextAreaPixels => {
                let h = (ctx.rows as f32 * ctx.cell_height_px).round().max(0.0) as u32;
                let w = (ctx.cols as f32 * ctx.cell_width_px).round().max(0.0) as u32;
                Some(format!("\x1b[4;{h};{w}t").into_bytes())
            }
            TerminalQuery::CellSizePixels => {
                let h = ctx.cell_height_px.round().max(1.0) as u32;
                let w = ctx.cell_width_px.round().max(1.0) as u32;
                Some(format!("\x1b[6;{h};{w}t").into_bytes())
            }
            TerminalQuery::TextAreaCells => {
                Some(format!("\x1b[8;{};{}t", ctx.rows, ctx.cols).into_bytes())
            }
            TerminalQuery::FrameProbe(payload) => probe.handle_command(payload),
            TerminalQuery::DecrqmPrivateMode(mode) => {
                if *mode == waylode_vt::MODE_GRAPHEME_CLUSTERING {
                    let state = if ctx.mode_2027 { 1 } else { 2 };
                    Some(format!("\x1b[?{mode};{state}$y").into_bytes())
                } else {
                    Some(format!("\x1b[?{mode};0$y").into_bytes())
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Incremental byte-stream scanner that detects PTY queries across arbitrary chunk boundaries.
#[derive(Debug)]
pub struct ReplyScanner {
    state: ScanState,
    buf: Vec<u8>,
}

impl Default for ReplyScanner {
    fn default() -> Self {
        Self {
            state: ScanState::Ground,
            buf: Vec::with_capacity(64),
        }
    }
}

/// One scanned event in a chunk: feed `bytes[..end_offset]` into `VtCore`, then answer `query`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedQuery {
    /// Byte index in the current chunk immediately after the query sequence.
    pub end_offset: usize,
    pub query: TerminalQuery,
}

const MAX_SEQ_LEN: usize = 512;

impl ReplyScanner {
    /// Scans `bytes` and returns all queries discovered, with their end byte offsets inside `bytes`.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<ScannedQuery> {
        let mut out = Vec::new();
        for (idx, &b) in bytes.iter().enumerate() {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.state = ScanState::Escape;
                        self.buf.clear();
                    }
                }
                ScanState::Escape => match b {
                    b'[' => {
                        self.state = ScanState::Csi;
                        self.buf.clear();
                    }
                    b']' => {
                        self.state = ScanState::Osc;
                        self.buf.clear();
                    }
                    0x1b => {
                        self.buf.clear();
                    }
                    _ => {
                        self.state = ScanState::Ground;
                    }
                },
                ScanState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        if let Some(query) = parse_csi_query(&self.buf, b) {
                            out.push(ScannedQuery {
                                end_offset: idx + 1,
                                query,
                            });
                        }
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.buf.clear();
                        self.state = ScanState::Escape;
                    } else if self.buf.len() < MAX_SEQ_LEN {
                        self.buf.push(b);
                    } else {
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::Osc => {
                    if b == 0x07 {
                        if let Some(query) = parse_osc_query(&self.buf) {
                            out.push(ScannedQuery {
                                end_offset: idx + 1,
                                query,
                            });
                        }
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::OscEscape;
                    } else if self.buf.len() < MAX_SEQ_LEN {
                        self.buf.push(b);
                    } else {
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::OscEscape => {
                    if b == b'\\' {
                        if let Some(query) = parse_osc_query(&self.buf) {
                            out.push(ScannedQuery {
                                end_offset: idx + 1,
                                query,
                            });
                        }
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    } else if b == b'[' {
                        self.buf.clear();
                        self.state = ScanState::Csi;
                    } else if b == b']' {
                        self.buf.clear();
                        self.state = ScanState::Osc;
                    } else {
                        self.buf.clear();
                        self.state = ScanState::Ground;
                    }
                }
            }
        }
        out
    }
}

fn parse_csi_query(params: &[u8], final_byte: u8) -> Option<TerminalQuery> {
    match final_byte {
        b'n' => match params {
            b"5" => Some(TerminalQuery::DeviceStatus),
            b"6" => Some(TerminalQuery::CursorPosition),
            _ => None,
        },
        b'c' => match params {
            b"" | b"0" => Some(TerminalQuery::PrimaryDeviceAttributes),
            b">" | b">0" => Some(TerminalQuery::SecondaryDeviceAttributes),
            _ => None,
        },
        b't' => match params {
            b"14" => Some(TerminalQuery::TextAreaPixels),
            b"16" => Some(TerminalQuery::CellSizePixels),
            b"18" => Some(TerminalQuery::TextAreaCells),
            _ => None,
        },
        b'p' => {
            if let Some(rest) = params.strip_prefix(b"?").and_then(|s| s.strip_suffix(b"$")) {
                if let Ok(mode_str) = std::str::from_utf8(rest) {
                    if let Ok(mode) = mode_str.parse::<u16>() {
                        if mode == waylode_vt::MODE_GRAPHEME_CLUSTERING {
                            return Some(TerminalQuery::DecrqmPrivateMode(mode));
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_osc_query(body: &[u8]) -> Option<TerminalQuery> {
    let text = std::str::from_utf8(body).ok()?;
    let (code, rest) = text.split_once(';')?;
    match code {
        "10" if rest == "?" => Some(TerminalQuery::ColorQuery(10)),
        "11" if rest == "?" => Some(TerminalQuery::ColorQuery(11)),
        "12" if rest == "?" => Some(TerminalQuery::ColorQuery(12)),
        "7700" => Some(TerminalQuery::FrameProbe(rest.to_owned())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanner_handles_queries_split_across_chunks() {
        let mut scanner = ReplyScanner::default();
        assert!(scanner.scan(b"hello \x1b[").is_empty());
        let found = scanner.scan(b"6n world").into_iter().collect::<Vec<_>>();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].end_offset, 2);
        assert_eq!(found[0].query, TerminalQuery::CursorPosition);
    }

    #[test]
    fn osc_7700_frame_probe_formats_reply_for_tui_redraw_bench() {
        let mut scanner = ReplyScanner::default();
        let mut probe = FrameProbe::default();
        let ctx = QueryContext::default();

        let start = scanner.scan(b"\x1b]7700;frames-start;period=16.67\x07");
        assert_eq!(start.len(), 1);
        assert!(start[0].query.format_reply(&ctx, &mut probe).is_none());
        assert!(probe.is_running());

        probe.record_frame_ms(16.0);
        probe.record_frame_ms(16.5);
        probe.record_frame_ms(30.0); // > 1.5 * 16.67 => dropped

        let stop = scanner.scan(b"\x1b]7700;frames-stop\x07");
        assert_eq!(stop.len(), 1);
        let reply = stop[0]
            .query
            .format_reply(&ctx, &mut probe)
            .expect("frames-stop reply");
        let reply_str = String::from_utf8(reply).unwrap();
        assert!(reply_str.starts_with("\x1b]7700;frames;"));
        assert!(reply_str.ends_with('\x07'));
        assert!(reply_str.contains("n=3;dropped=1;"));
        assert!(reply_str.contains("period=16.67;"));
    }

    #[test]
    fn replies_cover_dsr_da_color_and_size_queries() {
        let mut probe = FrameProbe::default();
        let ctx = QueryContext {
            cursor_row_1based: 5,
            cursor_col_1based: 12,
            rows: 30,
            cols: 100,
            cell_width_px: 9.0,
            cell_height_px: 18.0,
            ..QueryContext::default()
        };
        assert_eq!(
            TerminalQuery::DeviceStatus.format_reply(&ctx, &mut probe),
            Some(b"\x1b[0n".to_vec())
        );
        assert_eq!(
            TerminalQuery::CursorPosition.format_reply(&ctx, &mut probe),
            Some(b"\x1b[5;12R".to_vec())
        );
        assert_eq!(
            TerminalQuery::PrimaryDeviceAttributes.format_reply(&ctx, &mut probe),
            Some(b"\x1b[?62;22c".to_vec())
        );
        assert_eq!(
            TerminalQuery::SecondaryDeviceAttributes.format_reply(&ctx, &mut probe),
            Some(b"\x1b[>0;10;1c".to_vec())
        );
        assert_eq!(
            TerminalQuery::ColorQuery(10).format_reply(&ctx, &mut probe),
            Some(b"\x1b]10;rgb:e6e6/eded/f3f3\x1b\\".to_vec())
        );
        assert_eq!(
            TerminalQuery::TextAreaPixels.format_reply(&ctx, &mut probe),
            Some(b"\x1b[4;540;900t".to_vec())
        );
        assert_eq!(
            TerminalQuery::CellSizePixels.format_reply(&ctx, &mut probe),
            Some(b"\x1b[6;18;9t".to_vec())
        );
        assert_eq!(
            TerminalQuery::TextAreaCells.format_reply(&ctx, &mut probe),
            Some(b"\x1b[8;30;100t".to_vec())
        );
    }

    #[test]
    fn record_paint_at_ignores_first_paint_baseline_and_tracks_subsequent_intervals() {
        use std::time::Duration;

        let mut probe = FrameProbe::default();
        let t0 = Instant::now();
        // Inactive probe ignores paints.
        probe.record_paint_at(t0);
        assert!(probe.stop().is_none());

        probe.start(Some(16.67));
        // First paint sets baseline only (no interval recorded yet).
        probe.record_paint_at(t0);
        // Subsequent paints record paint-to-paint deltas.
        probe.record_paint_at(t0 + Duration::from_millis(16));
        probe.record_paint_at(t0 + Duration::from_millis(32));
        probe.record_paint_at(t0 + Duration::from_millis(64));

        let stats = probe.stop().expect("frame stats after 3 intervals");
        assert_eq!(stats.intervals, 3);
        assert_eq!(stats.dropped, 1);
        assert!((stats.p50_ms - 16.0).abs() < 0.5);
    }

    #[test]
    fn xtwinops_pixel_replies_round_fractional_cell_metrics_accurately() {
        let mut probe = FrameProbe::default();
        let ctx = QueryContext {
            rows: 24,
            cols: 80,
            cell_width_px: 7.8,
            cell_height_px: 15.6,
            ..QueryContext::default()
        };
        // 24 * 15.6 = 374.4 -> 374; 80 * 7.8 = 624.0 -> 624.
        assert_eq!(
            TerminalQuery::TextAreaPixels.format_reply(&ctx, &mut probe),
            Some(b"\x1b[4;374;624t".to_vec())
        );
        // 15.6 -> 16; 7.8 -> 8.
        assert_eq!(
            TerminalQuery::CellSizePixels.format_reply(&ctx, &mut probe),
            Some(b"\x1b[6;16;8t".to_vec())
        );
    }
}
