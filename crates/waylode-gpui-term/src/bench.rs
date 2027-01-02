// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Built-in headless/live PTY benchmark harness (`--local-pty-bench --bench-runs <N> --agent`).
//!
//! Spawns a real OS PTY via `portable-pty` per run with a real child process
//! (`waylode-gpui-term --bench-pty-child`) running inside the PTY slave:
//! 1. Child writes full-screen 80x24 alternate-screen redraws (`OSC 7700` frame probe + per-frame timing)
//! 2. Child sends periodic `ESC[6n` DSR queries and waits for the parent terminal's `ESC[row;colR` reply
//! 3. Parent pumps PTY output through `TerminalPaneState::feed`, records frame times, and writes replies back
//! 4. Parent samples resident memory (`RSS` MiB) and idle CPU (`%` of one core via `getrusage`)
//!
//! Computes full distribution spread (`min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`)
//! across all `N >= 7` runs and renders both JSON and Markdown artifacts.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{px, SharedString, TextSystem, WindowTextSystem};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};

use crate::terminal::TerminalPaneState;
use crate::view::{
    build_cell_text_run, build_cell_text_run_with_ligatures, group_row_shaping_runs,
    measure_monospace_cell_metrics, shape_terminal_row, ShapedCellCache, ShapedCellKey,
    ShapedRowCache, ShapedRowKey, TerminalFontConfig, DEFAULT_SHAPED_CELL_CACHE_CAPACITY,
    DEFAULT_SHAPED_ROW_CACHE_CAPACITY,
};

/// Full distribution spread for a metric across repeated runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpreadStats {
    pub n: usize,
    pub min: f64,
    pub p25: f64,
    pub median: f64,
    pub p75: f64,
    pub iqr: f64,
    pub p95: f64,
    pub max: f64,
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Computes `min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max` from raw samples.
pub fn compute_spread(samples: &[f64]) -> SpreadStats {
    let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    if sorted.is_empty() {
        return SpreadStats {
            n: 0,
            min: 0.0,
            p25: 0.0,
            median: 0.0,
            p75: 0.0,
            iqr: 0.0,
            p95: 0.0,
            max: 0.0,
        };
    }
    let min = sorted[0];
    let p25 = percentile_sorted(&sorted, 0.25);
    let median = percentile_sorted(&sorted, 0.50);
    let p75 = percentile_sorted(&sorted, 0.75);
    let p95 = percentile_sorted(&sorted, 0.95);
    let max = *sorted.last().unwrap();
    SpreadStats {
        n: sorted.len(),
        min: round4(min),
        p25: round4(p25),
        median: round4(median),
        p75: round4(p75),
        iqr: round4(p75 - p25),
        p95: round4(p95),
        max: round4(max),
    }
}

/// Single benchmark run measurements.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchRunRecord {
    pub run_index: usize,
    pub pty_chunk_process_p50_ms: f64,
    pub pty_chunk_process_p95_ms: f64,
    pub dsr_latency_p50_ms: f64,
    pub dsr_latency_p95_ms: f64,
    pub dsr_samples: usize,
    pub osc7700_reply_received: bool,
    pub rss_mib: Option<f64>,
    pub idle_cpu_pct: f64,
    pub redraw_frames: usize,
    pub redraw_bytes: usize,
}

/// Aggregated report written to `docs/perf-data/stage1-gpui-terminal-bench.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema_version: u32,
    pub benchmark: String,
    pub build_profile: String,
    pub platform: String,
    pub arch: String,
    pub gpui_version: String,
    pub ptyd_protocol: u32,
    pub agent_mode: bool,
    pub scrollback_rows: usize,
    pub grid_cols: usize,
    pub grid_rows: usize,
    pub bench_runs: usize,
    pub runs: Vec<BenchRunRecord>,
    pub summary: BenchSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchSummary {
    pub pty_chunk_process_p50_ms: SpreadStats,
    pub pty_chunk_process_p95_ms: SpreadStats,
    pub dsr_latency_p50_ms: SpreadStats,
    pub dsr_latency_p95_ms: SpreadStats,
    pub rss_mib: Option<SpreadStats>,
    pub idle_cpu_pct: SpreadStats,
}

/// Configuration for `--local-pty-bench`.
#[derive(Debug, Clone)]
pub struct BenchConfig {
    pub runs: usize,
    pub agent_mode: bool,
    pub cols: u16,
    pub rows: u16,
    pub redraw_frames: usize,
    pub idle_duration_ms: u64,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            runs: 7,
            agent_mode: true,
            cols: 80,
            rows: 24,
            redraw_frames: 120,
            idle_duration_ms: 400,
        }
    }
}

/// Samples current resident set size in MiB, returning `None` when unavailable
/// on the current platform or if `/proc/self/statm` cannot be read.
pub fn sample_rss_mib() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let mut parts = statm.split_whitespace();
            let _size = parts.next();
            if let Some(resident_pages) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                // SAFETY: `sysconf(_SC_PAGESIZE)` is thread-safe and has no side effects.
                let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
                return Some((resident_pages * page_size) as f64 / (1024.0 * 1024.0));
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Returns process CPU time (user + system) in seconds.
fn process_cpu_seconds() -> f64 {
    #[cfg(unix)]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `getrusage(RUSAGE_SELF, ...)` writes into the valid `rusage` pointer.
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        if rc == 0 {
            let u = unsafe { usage.assume_init() };
            let user = u.ru_utime.tv_sec as f64 + (u.ru_utime.tv_usec as f64 / 1_000_000.0);
            let sys = u.ru_stime.tv_sec as f64 + (u.ru_stime.tv_usec as f64 / 1_000_000.0);
            return user + sys;
        }
        0.0
    }
    #[cfg(not(unix))]
    {
        0.0
    }
}

fn build_redraw_frame(index: usize, cols: usize, rows: usize) -> String {
    const GLYPHS: &[char] = &[
        'a', 'b', 'c', 'd', 'e', 'f', '0', '1', '2', '3', '4', '5', ' ', '─', '│', '✓',
    ];
    let mut out = String::with_capacity(rows * (cols + 16));
    for r in 0..rows {
        let color = 31 + ((index + r) % 6);
        out.push_str(&format!("\x1b[{};1H\x1b[{color}m", r + 1));
        for c in 0..cols {
            out.push(GLYPHS[(index + r * 7 + c) % GLYPHS.len()]);
        }
    }
    out.push_str("\x1b[0m");
    out
}

/// Put stdin into raw no-echo mode inside the PTY slave so terminal replies arrive immediately.
#[cfg(unix)]
fn set_stdin_raw() {
    let mut termios = std::mem::MaybeUninit::<libc::termios>::zeroed();
    // SAFETY: stdin fd 0 is a valid PTY slave in `--bench-pty-child`.
    unsafe {
        if libc::tcgetattr(0, termios.as_mut_ptr()) == 0 {
            let mut t = termios.assume_init();
            libc::cfmakeraw(&mut t);
            let _ = libc::tcsetattr(0, libc::TCSANOW, &t);
        }
    }
}

#[cfg(not(unix))]
fn set_stdin_raw() {}

fn read_until_byte(stdin: &mut impl Read, needle: u8) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    let mut b = [0u8; 1];
    while out.len() < 512 {
        let n = stdin.read(&mut b)?;
        if n == 0 {
            break;
        }
        out.push(b[0]);
        if b[0] == needle {
            break;
        }
    }
    Ok(out)
}

/// Entrypoint executed inside the OS PTY slave by `--bench-pty-child`.
/// Emits redraw frames, times synchronous `ESC[6n` DSR round-trips, verifies
/// `OSC 7700` frame-probe reply, and emits a JSON summary line on stdout before exit.
pub fn run_bench_pty_child(frames: usize, cols: usize, rows: usize) -> Result<(), String> {
    set_stdin_raw();
    let mut stdout = std::io::stdout().lock();
    let mut stdin = std::io::stdin().lock();

    let mut dsr_samples_ms = Vec::new();
    let mut total_bytes = 0usize;

    let start_seq = b"\x1b[?1049h\x1b[?25l\x1b]7700;frames-start;period=16.67\x07";
    stdout
        .write_all(start_seq)
        .map_err(|e| format!("child write start_seq: {e}"))?;
    stdout.flush().map_err(|e| format!("child flush: {e}"))?;
    total_bytes += start_seq.len();

    for idx in 0..frames {
        let frame = build_redraw_frame(idx, cols, rows);
        stdout
            .write_all(frame.as_bytes())
            .map_err(|e| format!("child write frame: {e}"))?;
        total_bytes += frame.len();

        if idx % 8 == 0 {
            let t0 = Instant::now();
            stdout
                .write_all(b"\x1b[6n")
                .map_err(|e| format!("child write DSR: {e}"))?;
            stdout
                .flush()
                .map_err(|e| format!("child flush DSR: {e}"))?;
            total_bytes += 4;
            let reply = read_until_byte(&mut stdin, b'R')
                .map_err(|e| format!("child read DSR reply: {e}"))?;
            if reply.ends_with(b"R") {
                dsr_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    let stop_seq = b"\x1b]7700;frames-stop\x07";
    stdout
        .write_all(stop_seq)
        .map_err(|e| format!("child write frames-stop: {e}"))?;
    stdout
        .flush()
        .map_err(|e| format!("child flush frames-stop: {e}"))?;
    total_bytes += stop_seq.len();

    let probe_reply =
        read_until_byte(&mut stdin, 0x07).map_err(|e| format!("child read OSC 7700: {e}"))?;
    let osc7700_ok = probe_reply
        .windows(b"7700;frames;".len())
        .any(|w| w == b"7700;frames;");

    let summary = ChildBenchPayload {
        dsr_samples_ms,
        osc7700_ok,
        total_bytes,
    };
    let json = serde_json::to_string(&summary).map_err(|e| format!("child json: {e}"))?;
    let footer = format!("\x1b[?25h\x1b[?1049l\n__WAYLODE_CHILD_JSON__:{json}__END__\n");
    stdout
        .write_all(footer.as_bytes())
        .map_err(|e| format!("child write footer: {e}"))?;
    stdout
        .flush()
        .map_err(|e| format!("child flush footer: {e}"))?;
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
struct ChildBenchPayload {
    dsr_samples_ms: Vec<f64>,
    osc7700_ok: bool,
    total_bytes: usize,
}

fn run_single_pty_bench(run_index: usize, cfg: &BenchConfig) -> Result<BenchRunRecord, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: cfg.rows,
            cols: cfg.cols,
            pixel_width: cfg.cols * 8,
            pixel_height: cfg.rows * 16,
        })
        .map_err(|e| format!("openpty failed: {e}"))?;

    let mut cmd = CommandBuilder::new(exe);
    cmd.args([
        "--bench-pty-child",
        &cfg.redraw_frames.to_string(),
        &cfg.cols.to_string(),
        &cfg.rows.to_string(),
    ]);
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("spawn PTY child failed: {e}"))?;
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("clone PTY reader failed: {e}"))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("take PTY writer failed: {e}"))?;

    let mut pane =
        TerminalPaneState::new(cfg.rows as usize, cfg.cols as usize, cfg.agent_mode, None);

    let mut chunk_process_times_ms = Vec::new();
    let mut raw_tail = Vec::<u8>::new();
    let mut buf = [0u8; 16 * 1024];

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                let t0 = Instant::now();
                let replies = pane.feed(chunk);
                let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
                // Record PTY-chunk VT processing time separately from frame intervals;
                // FrameProbe is reserved for actual paint-to-paint frame boundaries.
                chunk_process_times_ms.push(dt_ms);

                for reply in replies {
                    let _ = writer.write_all(&reply);
                    let _ = writer.flush();
                }

                raw_tail.extend_from_slice(chunk);
                if raw_tail.len() > 8192 {
                    let drain = raw_tail.len() - 8192;
                    raw_tail.drain(..drain);
                }
                if raw_tail.windows(b"__END__".len()).any(|w| w == b"__END__") {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let _ = child.wait();
    drop(writer);
    drop(pair.master);

    // Parse child payload containing real DSR round-trip samples and OSC 7700 verification.
    let tail_str = String::from_utf8_lossy(&raw_tail);
    let child_payload: ChildBenchPayload = tail_str
        .split("__WAYLODE_CHILD_JSON__:")
        .nth(1)
        .and_then(|rest| rest.split("__END__").next())
        .and_then(|json| serde_json::from_str(json).ok())
        .ok_or_else(|| "missing __WAYLODE_CHILD_JSON__ payload from PTY child".to_owned())?;

    // Measure idle CPU over quiet window while pane stays resident in memory.
    let cpu_before = process_cpu_seconds();
    let wall_before = Instant::now();
    std::thread::sleep(Duration::from_millis(cfg.idle_duration_ms));
    let wall_s = wall_before.elapsed().as_secs_f64().max(0.001);
    let cpu_after = process_cpu_seconds();
    let idle_cpu_pct = ((cpu_after - cpu_before).max(0.0) / wall_s) * 100.0;

    let rss_mib = sample_rss_mib();
    // Keep pane alive across the RSS and idle CPU measurement window.
    let _keep_alive = pane.rows();

    chunk_process_times_ms.sort_by(|a, b| a.total_cmp(b));
    let mut dsr_sorted = child_payload.dsr_samples_ms;
    dsr_sorted.sort_by(|a, b| a.total_cmp(b));

    Ok(BenchRunRecord {
        run_index,
        pty_chunk_process_p50_ms: round4(percentile_sorted(&chunk_process_times_ms, 0.50)),
        pty_chunk_process_p95_ms: round4(percentile_sorted(&chunk_process_times_ms, 0.95)),
        dsr_latency_p50_ms: round4(percentile_sorted(&dsr_sorted, 0.50)),
        dsr_latency_p95_ms: round4(percentile_sorted(&dsr_sorted, 0.95)),
        dsr_samples: dsr_sorted.len(),
        osc7700_reply_received: child_payload.osc7700_ok,
        rss_mib: rss_mib.map(round4),
        idle_cpu_pct: round4(idle_cpu_pct),
        redraw_frames: cfg.redraw_frames,
        redraw_bytes: child_payload.total_bytes,
    })
}

/// Runs `cfg.runs` repeated live PTY benchmarks and returns the aggregated report.
pub fn run_local_pty_bench(cfg: &BenchConfig) -> Result<BenchReport, String> {
    let runs_count = cfg.runs.max(1);
    let mut runs = Vec::with_capacity(runs_count);
    for idx in 1..=runs_count {
        let rec = run_single_pty_bench(idx, cfg)?;
        runs.push(rec);
    }

    let rss_samples: Vec<f64> = runs.iter().filter_map(|r| r.rss_mib).collect();
    let summary = BenchSummary {
        pty_chunk_process_p50_ms: compute_spread(
            &runs
                .iter()
                .map(|r| r.pty_chunk_process_p50_ms)
                .collect::<Vec<_>>(),
        ),
        pty_chunk_process_p95_ms: compute_spread(
            &runs
                .iter()
                .map(|r| r.pty_chunk_process_p95_ms)
                .collect::<Vec<_>>(),
        ),
        dsr_latency_p50_ms: compute_spread(
            &runs
                .iter()
                .map(|r| r.dsr_latency_p50_ms)
                .collect::<Vec<_>>(),
        ),
        dsr_latency_p95_ms: compute_spread(
            &runs
                .iter()
                .map(|r| r.dsr_latency_p95_ms)
                .collect::<Vec<_>>(),
        ),
        rss_mib: (!rss_samples.is_empty()).then(|| compute_spread(&rss_samples)),
        idle_cpu_pct: compute_spread(&runs.iter().map(|r| r.idle_cpu_pct).collect::<Vec<_>>()),
    };

    let build_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };

    Ok(BenchReport {
        schema_version: 1,
        benchmark: "stage1-gpui-terminal-local-pty".to_owned(),
        build_profile: build_profile.to_owned(),
        platform: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        gpui_version: "0.3.0".to_owned(),
        ptyd_protocol: crate::ptyd::PROTOCOL,
        agent_mode: cfg.agent_mode,
        scrollback_rows: crate::terminal::scrollback_for_session(cfg.agent_mode, None),
        grid_cols: cfg.cols as usize,
        grid_rows: cfg.rows as usize,
        bench_runs: runs_count,
        runs,
        summary,
    })
}

/// Renders a Markdown summary table with full spread (`min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`).
pub fn render_markdown_report(report: &BenchReport) -> String {
    let mut md = String::new();
    md.push_str("# Stage 1 GPUI Terminal Local-PTY Benchmark\n\n");
    md.push_str(&format!(
        "- **Crate**: `crates/waylode-gpui-term` (GPUI `={}`, `waylode-ptyd` protocol `v{}`)\n",
        report.gpui_version, report.ptyd_protocol
    ));
    md.push_str(&format!(
        "- **Environment**: `{}` / `{}` (`{}` build profile)\n",
        report.platform, report.arch, report.build_profile
    ));
    md.push_str(&format!(
        "- **Mode**: `agent_mode={}`, scrollback `{}`, grid `{}x{}`, repeated runs `N={}`\n\n",
        report.agent_mode,
        report.scrollback_rows,
        report.grid_cols,
        report.grid_rows,
        report.bench_runs
    ));

    md.push_str("## Aggregated Spread Across Runs\n\n");
    md.push_str("| Metric | min | p25 | median | p75 | iqr | p95 | max |\n");
    md.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");

    let rows = [
        (
            "PTY-chunk processing p50 (ms)",
            Some(&report.summary.pty_chunk_process_p50_ms),
        ),
        (
            "PTY-chunk processing p95 (ms)",
            Some(&report.summary.pty_chunk_process_p95_ms),
        ),
        (
            "Input/DSR latency p50 (ms)",
            Some(&report.summary.dsr_latency_p50_ms),
        ),
        (
            "Input/DSR latency p95 (ms)",
            Some(&report.summary.dsr_latency_p95_ms),
        ),
        ("Resident memory RSS (MiB)", report.summary.rss_mib.as_ref()),
        ("Idle CPU (% of 1 core)", Some(&report.summary.idle_cpu_pct)),
    ];
    for (label, stats) in rows {
        if let Some(s) = stats {
            md.push_str(&format!(
                "| {label} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} |\n",
                s.min, s.p25, s.median, s.p75, s.iqr, s.p95, s.max
            ));
        } else {
            md.push_str(&format!(
                "| {label} | n/a | n/a | n/a | n/a | n/a | n/a | n/a |\n"
            ));
        }
    }

    md.push_str("\n## Per-Run Measurements\n\n");
    md.push_str("| Run | PTY-chunk p50 (ms) | PTY-chunk p95 (ms) | DSR p50 (ms) | DSR p95 (ms) | DSR n | OSC 7700 | RSS (MiB) | Idle CPU (%) |\n");
    md.push_str("| ---: | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |\n");
    for r in &report.runs {
        let rss_cell = r
            .rss_mib
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "n/a".to_owned());
        md.push_str(&format!(
            "| {} | {:.4} | {:.4} | {:.4} | {:.4} | {} | {} | {} | {:.4} |\n",
            r.run_index,
            r.pty_chunk_process_p50_ms,
            r.pty_chunk_process_p95_ms,
            r.dsr_latency_p50_ms,
            r.dsr_latency_p95_ms,
            r.dsr_samples,
            if r.osc7700_reply_received {
                "ok"
            } else {
                "miss"
            },
            rss_cell,
            r.idle_cpu_pct
        ));
    }
    md
}

/// Writes JSON and Markdown reports to disk, creating parent directories if needed.
pub fn write_reports(
    report: &BenchReport,
    json_out: Option<&Path>,
    md_out: Option<&Path>,
) -> Result<(), String> {
    if let Some(path) = json_out {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
        }
        let json = serde_json::to_string_pretty(report)
            .map_err(|e| format!("serialize report failed: {e}"))?;
        std::fs::write(path, format!("{json}\n"))
            .map_err(|e| format!("write {} failed: {e}", path.display()))?;
    }
    if let Some(path) = md_out {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
        }
        let md = render_markdown_report(report);
        std::fs::write(path, md).map_err(|e| format!("write {} failed: {e}", path.display()))?;
    }
    Ok(())
}

/// Stage 1 per-cell shaping benchmark report comparing cached per-cell shaping,
/// uncached per-cell shaping, and row-wide shaping against real GPUI `WindowTextSystem`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerCellShapingBenchReport {
    pub frames: usize,
    pub cols: usize,
    pub rows: usize,
    pub font_family: String,
    pub font_size_px: f32,
    pub measured_cell_width_px: f32,
    pub measured_cell_height_px: f32,
    pub total_cells_shaped_or_hit: u64,
    pub cache_entries: usize,
    pub cache_capacity: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub cache_hit_rate: f64,
    pub cold_per_cell_ms: f64,
    pub warm_per_cell_p50_ms: f64,
    pub warm_per_cell_p95_ms: f64,
    pub uncached_per_cell_p50_ms: f64,
    pub row_wide_baseline_p50_ms: f64,
}

fn build_unicode_redraw_frame(index: usize, cols: usize, rows: usize) -> String {
    const TOKENS: &[&str] = &[
        "a",
        "b",
        "c",
        "0",
        "1",
        "─",
        "│",
        "✓",
        " ",
        "e\u{0301}",
        "世",
        "🚀",
    ];
    let mut out = String::with_capacity(rows * (cols * 2 + 16));
    for r in 0..rows {
        let color = 31 + ((index + r) % 6);
        out.push_str(&format!("\x1b[{};1H\x1b[{color}m", r + 1));
        let mut col = 0usize;
        let mut step = 0usize;
        while col < cols {
            let tok = TOKENS[(index + r * 5 + step) % TOKENS.len()];
            let width = if tok == "世" || tok == "🚀" { 2 } else { 1 };
            if col + width > cols {
                out.push(' ');
                col += 1;
            } else {
                out.push_str(tok);
                col += width;
            }
            step += 1;
        }
    }
    out.push_str("\x1b[0m");
    out
}

/// Benchmarks Stage 1 per-cell cached glyph shaping against uncached per-cell and
/// row-wide shaping over `frames` full-screen mixed-Unicode redraws using GPUI's
/// real headless `WindowTextSystem`.
pub fn run_per_cell_shaping_bench(
    frames: usize,
    cols: usize,
    rows: usize,
) -> PerCellShapingBenchReport {
    run_per_cell_shaping_bench_with_ligatures(frames, cols, rows, false)
}

/// Benchmarks cached glyph shaping with `ligatures` toggled off (fast per-cell path)
/// or on (contiguous same-style run shaping with OpenType `calt`/`liga`).
pub fn run_per_cell_shaping_bench_with_ligatures(
    frames: usize,
    cols: usize,
    rows: usize,
    ligatures: bool,
) -> PerCellShapingBenchReport {
    let frames = frames.max(2);
    let platform = gpui_platform::current_platform(true);
    let text_system = Arc::new(TextSystem::new(platform.text_system()));
    let window_text_system = WindowTextSystem::new(text_system);

    let font_cfg = TerminalFontConfig::default().with_ligatures(ligatures);
    let base_font = font_cfg.to_gpui_font();
    let font_size = px(font_cfg.font_size_px);
    let metrics = measure_monospace_cell_metrics(&window_text_system, &base_font, font_size, 1.0);

    let mut pane = TerminalPaneState::new(rows, cols, true, None);
    pane.set_cell_metrics(metrics.cell_width_px, metrics.cell_height_px);
    let mut cache = ShapedCellCache::new(DEFAULT_SHAPED_CELL_CACHE_CAPACITY);
    cache.sync_metrics(metrics.font_id, metrics.font_size_px, metrics.scale_factor);

    let mut cached_frame_times_ms = Vec::with_capacity(frames);
    let mut uncached_frame_times_ms = Vec::with_capacity(frames.min(6));
    let mut row_wide_frame_times_ms = Vec::with_capacity(frames);

    for idx in 0..frames {
        let frame_seq = build_unicode_redraw_frame(idx, cols, rows);
        let _ = pane.feed(frame_seq.as_bytes());
        let snap = pane.styled_viewport_snapshot();

        // 1. Cached shaping (per-cell when ligatures off, grouped runs when ligatures on).
        let t0 = Instant::now();
        for row in &snap.rows {
            for run_group in group_row_shaping_runs(&row.cells, ligatures) {
                let run_ligatures = ligatures && run_group.col_len > 1;
                let key = ShapedCellKey::with_ligatures(
                    SharedString::from(run_group.text.clone()),
                    run_group.style,
                    metrics.font_id,
                    metrics.font_size_px,
                    metrics.scale_factor,
                    run_ligatures,
                );
                let _shaped = cache.get_or_insert_with(key, || {
                    let run = build_cell_text_run_with_ligatures(
                        &base_font,
                        run_group.style,
                        run_group.text.len(),
                        run_ligatures,
                    );
                    window_text_system.shape_line(
                        SharedString::from(run_group.text.clone()),
                        font_size,
                        &[run],
                        None,
                    )
                });
            }
        }
        cached_frame_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        // 2. Uncached per-cell shaping (sampled on first 6 frames to keep test runtime fast).
        if idx < 6 {
            let t1 = Instant::now();
            for row in &snap.rows {
                for cell in &row.cells {
                    let run = build_cell_text_run(&base_font, cell.style, cell.text.len());
                    let _shaped = window_text_system.shape_line(
                        SharedString::from(cell.text.clone()),
                        font_size,
                        &[run],
                        None,
                    );
                }
            }
            uncached_frame_times_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
        }

        // 3. Row-wide shaping baseline (one shape_line per non-empty row).
        let t2 = Instant::now();
        for row in &snap.rows {
            if row.cells.is_empty() {
                continue;
            }
            let mut row_text = String::with_capacity(row.cells.len() * 2);
            let mut runs = Vec::with_capacity(row.cells.len());
            for cell in &row.cells {
                row_text.push_str(&cell.text);
                runs.push(build_cell_text_run(&base_font, cell.style, cell.text.len()));
            }
            let _shaped =
                window_text_system.shape_line(SharedString::from(row_text), font_size, &runs, None);
        }
        row_wide_frame_times_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
    }

    let cold_per_cell_ms = round4(cached_frame_times_ms[0]);
    let mut warm_sorted = cached_frame_times_ms[1..].to_vec();
    warm_sorted.sort_by(|a, b| a.total_cmp(b));
    uncached_frame_times_ms.sort_by(|a, b| a.total_cmp(b));
    row_wide_frame_times_ms.sort_by(|a, b| a.total_cmp(b));

    let stats = cache.stats();
    PerCellShapingBenchReport {
        frames,
        cols,
        rows,
        font_family: font_cfg.family.to_string(),
        font_size_px: font_cfg.font_size_px,
        measured_cell_width_px: metrics.cell_width_px,
        measured_cell_height_px: metrics.cell_height_px,
        total_cells_shaped_or_hit: stats.hits + stats.misses,
        cache_entries: stats.entries,
        cache_capacity: stats.capacity,
        cache_hits: stats.hits,
        cache_misses: stats.misses,
        cache_evictions: stats.evictions,
        cache_hit_rate: round4(stats.hit_rate()),
        cold_per_cell_ms,
        warm_per_cell_p50_ms: round4(percentile_sorted(&warm_sorted, 0.50)),
        warm_per_cell_p95_ms: round4(percentile_sorted(&warm_sorted, 0.95)),
        uncached_per_cell_p50_ms: round4(percentile_sorted(&uncached_frame_times_ms, 0.50)),
        row_wide_baseline_p50_ms: round4(percentile_sorted(&row_wide_frame_times_ms, 0.50)),
    }
}

/// Stage 1 full-row `ShapedLine` cache and dirty-row tracking benchmark report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowShapingBenchReport {
    pub frames: usize,
    pub cols: usize,
    pub rows: usize,
    pub ligatures: bool,
    pub font_family: String,
    pub font_size_px: f32,
    pub measured_cell_width_px: f32,
    pub measured_cell_height_px: f32,
    pub cold_full_screen_ms: f64,
    pub incremental_dirty_p50_ms: f64,
    pub incremental_dirty_p95_ms: f64,
    pub dirty_rows_per_incremental_frame: usize,
    pub row_cache_entries: usize,
    pub row_cache_capacity: usize,
    pub row_cache_hits: u64,
    pub row_cache_misses: u64,
    pub row_cache_evictions: u64,
    pub row_cache_hit_rate: f64,
    pub paint_calls_per_ascii_frame: usize,
    pub legacy_per_cell_paint_calls_per_frame: usize,
    pub paint_call_reduction_ratio: f64,
}

fn build_multicolor_ascii_frame(cols: usize, rows: usize) -> String {
    let mut out = String::with_capacity(rows * (cols + 32));
    for r in 0..rows {
        out.push_str(&format!("\x1b[{};1H", r + 1));
        for c in 0..cols {
            if c % 10 == 0 {
                let color = 31 + ((r + c / 10) % 6);
                out.push_str(&format!("\x1b[{color}m"));
            }
            let ch = (b'a' + ((r * 7 + c) % 26) as u8) as char;
            out.push(ch);
        }
    }
    out.push_str("\x1b[0m");
    out
}

/// Benchmarks full-row `ShapedLine` caching with dirty-row tracking across a cold
/// full-screen multi-color ASCII frame followed by `frames` incremental frames where
/// only the bottom 2 rows change while upper rows remain static.
pub fn run_row_shaping_bench(
    frames: usize,
    cols: usize,
    rows: usize,
    ligatures: bool,
) -> RowShapingBenchReport {
    let frames = frames.max(2);
    let platform = gpui_platform::current_platform(true);
    let text_system = Arc::new(TextSystem::new(platform.text_system()));
    let window_text_system = WindowTextSystem::new(text_system);

    let font_cfg = TerminalFontConfig::default().with_ligatures(ligatures);
    let base_font = font_cfg.to_gpui_font();
    let font_size = px(font_cfg.font_size_px);
    let metrics = measure_monospace_cell_metrics(&window_text_system, &base_font, font_size, 1.0);

    let mut pane = TerminalPaneState::new(rows, cols, true, None);
    pane.set_cell_metrics(metrics.cell_width_px, metrics.cell_height_px);
    let mut cache = ShapedRowCache::new(DEFAULT_SHAPED_ROW_CACHE_CAPACITY);
    cache.sync_metrics(
        metrics.font_id,
        metrics.font_size_px,
        metrics.scale_factor,
        ligatures,
    );

    // Frame 0: Cold full-screen multi-color ASCII frame.
    let initial_seq = build_multicolor_ascii_frame(cols, rows);
    let _ = pane.feed(initial_seq.as_bytes());
    let t0 = Instant::now();
    let snap0 = pane.cached_viewport_snapshot();
    let mut paint_calls_per_ascii_frame = 0usize;
    let mut legacy_per_cell_paint_calls_per_frame = 0usize;
    for row in &snap0.rows {
        if row.cells.is_empty() {
            continue;
        }
        legacy_per_cell_paint_calls_per_frame += row.cells.len();
        let key = ShapedRowKey::new(
            row.content_hash,
            metrics.font_id,
            metrics.font_size_px,
            metrics.scale_factor,
            ligatures,
        );
        let shaped_row = cache.get_or_insert_with(key, || {
            shape_terminal_row(
                &window_text_system,
                &base_font,
                font_size,
                metrics.cell_width_px,
                &row.cells,
                ligatures,
            )
        });
        paint_calls_per_ascii_frame += shaped_row.paint_call_count();
    }
    let cold_full_screen_ms = round4(t0.elapsed().as_secs_f64() * 1000.0);

    // Frames 1..frames: Incremental output updating only the bottom 2 rows.
    let dirty_target_rows = rows.min(2);
    let mut incremental_times_ms = Vec::with_capacity(frames);
    let mut last_dirty_count = 0usize;
    for idx in 0..frames {
        let mut update = String::with_capacity(dirty_target_rows * (cols + 24));
        for offset in 0..dirty_target_rows {
            let row_1based = rows - offset;
            let color = 31 + ((idx + offset) % 6);
            update.push_str(&format!(
                "\x1b[{row_1based};1H\x1b[{color}mframe={idx:04} row={row_1based:02} status=running\x1b[0m\x1b[K"
            ));
        }
        let _ = pane.feed(update.as_bytes());

        let t_inc = Instant::now();
        let snap = pane.cached_viewport_snapshot();
        last_dirty_count = snap.dirty_row_count;
        for row in &snap.rows {
            if row.cells.is_empty() {
                continue;
            }
            let key = ShapedRowKey::new(
                row.content_hash,
                metrics.font_id,
                metrics.font_size_px,
                metrics.scale_factor,
                ligatures,
            );
            let _shaped_row = cache.get_or_insert_with(key, || {
                shape_terminal_row(
                    &window_text_system,
                    &base_font,
                    font_size,
                    metrics.cell_width_px,
                    &row.cells,
                    ligatures,
                )
            });
        }
        incremental_times_ms.push(t_inc.elapsed().as_secs_f64() * 1000.0);
    }

    incremental_times_ms.sort_by(|a, b| a.total_cmp(b));
    let stats = cache.stats();
    let paint_call_reduction_ratio = if paint_calls_per_ascii_frame > 0 {
        round4(legacy_per_cell_paint_calls_per_frame as f64 / paint_calls_per_ascii_frame as f64)
    } else {
        0.0
    };

    RowShapingBenchReport {
        frames,
        cols,
        rows,
        ligatures,
        font_family: font_cfg.family.to_string(),
        font_size_px: font_cfg.font_size_px,
        measured_cell_width_px: metrics.cell_width_px,
        measured_cell_height_px: metrics.cell_height_px,
        cold_full_screen_ms,
        incremental_dirty_p50_ms: round4(percentile_sorted(&incremental_times_ms, 0.50)),
        incremental_dirty_p95_ms: round4(percentile_sorted(&incremental_times_ms, 0.95)),
        dirty_rows_per_incremental_frame: last_dirty_count,
        row_cache_entries: stats.entries,
        row_cache_capacity: stats.capacity,
        row_cache_hits: stats.hits,
        row_cache_misses: stats.misses,
        row_cache_evictions: stats.evictions,
        row_cache_hit_rate: round4(stats.hit_rate()),
        paint_calls_per_ascii_frame,
        legacy_per_cell_paint_calls_per_frame,
        paint_call_reduction_ratio,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_spread_calculates_exact_quartiles_and_iqr() {
        let spread = compute_spread(&[10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0]);
        assert_eq!(spread.n, 7);
        assert_eq!(spread.min, 10.0);
        assert_eq!(spread.p25, 25.0);
        assert_eq!(spread.median, 40.0);
        assert_eq!(spread.p75, 55.0);
        assert_eq!(spread.iqr, 30.0);
        assert_eq!(spread.max, 70.0);
    }

    #[test]
    fn stage1_per_cell_shaping_benchmark_reports_hit_rate_and_bounded_cache() {
        let report = run_per_cell_shaping_bench(24, 80, 24);
        assert!(report.measured_cell_width_px > 1.0);
        assert!(report.measured_cell_height_px >= report.font_size_px);
        assert!(report.cache_entries <= report.cache_capacity);
        assert!(
            report.cache_hit_rate >= 0.90,
            "expected >=90% steady-state glyph cache hit rate, got {:.4}",
            report.cache_hit_rate
        );
        assert!(
            report.warm_per_cell_p50_ms < report.uncached_per_cell_p50_ms,
            "expected cached warm p50 ({:.4}ms) < uncached per-cell p50 ({:.4}ms)",
            report.warm_per_cell_p50_ms,
            report.uncached_per_cell_p50_ms
        );
        eprintln!(
            "Stage 1 per-cell shaping bench (80x24 x {} frames, {}@{}px -> {:.2}x{:.2}px): cold={:.3}ms warm_p50={:.3}ms warm_p95={:.3}ms uncached_p50={:.3}ms row_wide_p50={:.3}ms hit_rate={:.2}% entries={}/{}",
            report.frames,
            report.font_family,
            report.font_size_px,
            report.measured_cell_width_px,
            report.measured_cell_height_px,
            report.cold_per_cell_ms,
            report.warm_per_cell_p50_ms,
            report.warm_per_cell_p95_ms,
            report.uncached_per_cell_p50_ms,
            report.row_wide_baseline_p50_ms,
            report.cache_hit_rate * 100.0,
            report.cache_entries,
            report.cache_capacity,
        );
    }

    #[test]
    fn stage1_ligatures_shaping_benchmark_stays_interactive_and_bounded() {
        let report = run_per_cell_shaping_bench_with_ligatures(24, 80, 24, true);
        assert!(report.measured_cell_width_px > 1.0);
        assert!(report.cache_entries <= report.cache_capacity);
        assert!(
            report.warm_per_cell_p50_ms < 16.0,
            "expected ligatures-enabled warm p50 < 16ms frame budget, got {:.4}ms",
            report.warm_per_cell_p50_ms
        );
        eprintln!(
            "Stage 1 ligatures shaping bench (80x24 x {} frames, ligatures=true): cold={:.3}ms warm_p50={:.3}ms warm_p95={:.3}ms hit_rate={:.2}% entries={}/{}",
            report.frames,
            report.cold_per_cell_ms,
            report.warm_per_cell_p50_ms,
            report.warm_per_cell_p95_ms,
            report.cache_hit_rate * 100.0,
            report.cache_entries,
            report.cache_capacity,
        );
    }

    #[test]
    fn stage1_dirty_row_shaping_benchmark_reports_cache_hits_and_paint_call_reduction() {
        let report = run_row_shaping_bench(30, 80, 24, false);
        assert!(report.measured_cell_width_px > 1.0);
        assert!(report.row_cache_entries <= report.row_cache_capacity);
        assert_eq!(
            report.paint_calls_per_ascii_frame, 24,
            "80x24 multi-color ASCII frame must submit exactly 24 ShapedLine::paint() calls"
        );
        assert_eq!(report.legacy_per_cell_paint_calls_per_frame, 80 * 24);
        assert!(report.paint_call_reduction_ratio >= 80.0);
        assert_eq!(report.dirty_rows_per_incremental_frame, 2);
        assert!(
            report.row_cache_hit_rate >= 0.85,
            "expected >=85% row cache hit rate on 2-dirty-row incremental output, got {:.4}",
            report.row_cache_hit_rate
        );
        eprintln!(
            "Stage 1 row shaping bench (80x24 x {} frames): cold={:.3}ms inc_p50={:.3}ms inc_p95={:.3}ms paint_calls={}/{} ({:.1}x reduction) row_hit_rate={:.2}% entries={}/{}",
            report.frames,
            report.cold_full_screen_ms,
            report.incremental_dirty_p50_ms,
            report.incremental_dirty_p95_ms,
            report.paint_calls_per_ascii_frame,
            report.legacy_per_cell_paint_calls_per_frame,
            report.paint_call_reduction_ratio,
            report.row_cache_hit_rate * 100.0,
            report.row_cache_entries,
            report.row_cache_capacity,
        );
    }
}
