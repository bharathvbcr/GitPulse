// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repeatable Stage 2 bridge benchmark harness.
//!
//! Runs `N >= 7` repeated rounds comparing:
//! 1. **Direct Rust Bridge** (`DirectBridge::dispatch` + `DirectBridge::emit`)
//!    against a **Tauri JSON IPC Baseline** (JSON request serialization +
//!    string command dispatch + JSON response serialization/deserialization +
//!    JSON event envelope framing),
//! 2. **Peak Resident Memory (`Peak RSS` MiB)** sampled from the OS (`VmHWM` on
//!    Linux, `ru_maxrss` on macOS/BSD), and
//! 3. **Idle CPU (%)** measured over a quiet idle interval while the bridge
//!    and event subscribers remain live.
//!
//! Reports full spread statistics (`min`, `p25`, `median`, `p75`, `iqr`,
//! `p95`, `max`) across all runs and writes machine-readable JSON.

use crate::bridge::{
    format_event_push_script_from_json, AccessibilityDisplay, BridgeCommand, BridgeEvent,
    BridgeResponse, DirectBridge, FrontendLogEntry, HostLoadPulseEvent, IdleMemoryMode,
    IdleMemorySettings, Transparency,
};
use serde::{Deserialize, Serialize};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Configuration for a repeated-run Stage 2 bridge benchmark.
#[derive(Debug, Clone, Copy)]
pub struct BenchConfig {
    /// Number of independent repeated runs (must be >= 7 for spread stability).
    pub runs: usize,
    /// Number of command round-trips and event dispatches per run.
    pub iterations: usize,
    /// Idle sleep window per run for idle CPU% sampling.
    pub idle_window_ms: u64,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            runs: 9,
            iterations: 5_000,
            idle_window_ms: 100,
        }
    }
}

/// Seven-point spread summary across repeated runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpreadStats {
    pub min: f64,
    pub p25: f64,
    pub median: f64,
    pub p75: f64,
    pub iqr: f64,
    pub p95: f64,
    pub max: f64,
}

/// Metrics recorded for a single benchmark run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSample {
    pub run_index: usize,
    pub direct_cmd_p50_us: f64,
    pub direct_cmd_p95_us: f64,
    pub tauri_json_cmd_p50_us: f64,
    pub tauri_json_cmd_p95_us: f64,
    pub direct_event_p50_us: f64,
    pub direct_event_p95_us: f64,
    pub tauri_json_event_p50_us: f64,
    pub tauri_json_event_p95_us: f64,
    pub peak_rss_mib: f64,
    pub idle_cpu_pct: f64,
}

/// Full benchmark report persisted to `docs/perf-data/stage2-gpui-shell-bench.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema_version: u32,
    pub crate_version: String,
    pub gpui_version: String,
    pub wry_version: String,
    pub target_os: String,
    pub target_arch: String,
    pub rss_metric: String,
    pub runs: usize,
    pub iterations_per_run: usize,
    pub idle_window_ms: u64,
    pub samples: Vec<RunSample>,
    pub summary: BenchSummary,
}

/// Spread statistics for every measured metric across all repeated runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchSummary {
    pub direct_cmd_p50_us: SpreadStats,
    pub direct_cmd_p95_us: SpreadStats,
    pub tauri_json_cmd_p50_us: SpreadStats,
    pub tauri_json_cmd_p95_us: SpreadStats,
    pub cmd_p50_speedup_ratio: f64,
    pub cmd_p95_speedup_ratio: f64,
    pub direct_event_p50_us: SpreadStats,
    pub direct_event_p95_us: SpreadStats,
    pub tauri_json_event_p50_us: SpreadStats,
    pub tauri_json_event_p95_us: SpreadStats,
    pub event_p50_speedup_ratio: f64,
    pub event_p95_speedup_ratio: f64,
    pub peak_rss_mib: SpreadStats,
    pub idle_cpu_pct: SpreadStats,
}

/// Executes the repeated-run benchmark suite and returns the full [`BenchReport`].
#[must_use]
pub fn run_bridge_benchmark(config: BenchConfig) -> BenchReport {
    let runs = config.runs.max(1);
    let iterations = config.iterations.max(100);
    let mut samples = Vec::with_capacity(runs);

    // Warm up allocator and caches once before recording runs.
    let warmup_bridge = DirectBridge::default();
    for _ in 0..200 {
        let _ = black_box(warmup_bridge.dispatch(BridgeCommand::HostPlatform));
        let _ = black_box(
            warmup_bridge.dispatch_wry_ipc(r#"{"id":1,"cmd":"cmd_host_platform","args":null}"#),
        );
    }

    for run_index in 0..runs {
        samples.push(measure_single_run(
            run_index + 1,
            iterations,
            config.idle_window_ms,
        ));
    }

    let direct_cmd_p50_us = compute_spread(&collect_metric(&samples, |s| s.direct_cmd_p50_us));
    let direct_cmd_p95_us = compute_spread(&collect_metric(&samples, |s| s.direct_cmd_p95_us));
    let tauri_json_cmd_p50_us =
        compute_spread(&collect_metric(&samples, |s| s.tauri_json_cmd_p50_us));
    let tauri_json_cmd_p95_us =
        compute_spread(&collect_metric(&samples, |s| s.tauri_json_cmd_p95_us));
    let direct_event_p50_us = compute_spread(&collect_metric(&samples, |s| s.direct_event_p50_us));
    let direct_event_p95_us = compute_spread(&collect_metric(&samples, |s| s.direct_event_p95_us));
    let tauri_json_event_p50_us =
        compute_spread(&collect_metric(&samples, |s| s.tauri_json_event_p50_us));
    let tauri_json_event_p95_us =
        compute_spread(&collect_metric(&samples, |s| s.tauri_json_event_p95_us));
    let peak_rss_mib = compute_spread(&collect_metric(&samples, |s| s.peak_rss_mib));
    let idle_cpu_pct = compute_spread(&collect_metric(&samples, |s| s.idle_cpu_pct));

    let cmd_p50_speedup_ratio = safe_ratio(tauri_json_cmd_p50_us.median, direct_cmd_p50_us.median);
    let cmd_p95_speedup_ratio = safe_ratio(tauri_json_cmd_p95_us.median, direct_cmd_p95_us.median);
    let event_p50_speedup_ratio =
        safe_ratio(tauri_json_event_p50_us.median, direct_event_p50_us.median);
    let event_p95_speedup_ratio =
        safe_ratio(tauri_json_event_p95_us.median, direct_event_p95_us.median);

    BenchReport {
        schema_version: 1,
        crate_version: env!("CARGO_PKG_VERSION").to_owned(),
        gpui_version: "0.3.0".to_owned(),
        wry_version: "0.58.2".to_owned(),
        target_os: std::env::consts::OS.to_owned(),
        target_arch: std::env::consts::ARCH.to_owned(),
        rss_metric: peak_rss_metric_source().to_owned(),
        runs,
        iterations_per_run: iterations,
        idle_window_ms: config.idle_window_ms,
        samples,
        summary: BenchSummary {
            direct_cmd_p50_us,
            direct_cmd_p95_us,
            tauri_json_cmd_p50_us,
            tauri_json_cmd_p95_us,
            cmd_p50_speedup_ratio,
            cmd_p95_speedup_ratio,
            direct_event_p50_us,
            direct_event_p95_us,
            tauri_json_event_p50_us,
            tauri_json_event_p95_us,
            event_p50_speedup_ratio,
            event_p95_speedup_ratio,
            peak_rss_mib,
            idle_cpu_pct,
        },
    }
}

fn measure_single_run(run_index: usize, iterations: usize, idle_window_ms: u64) -> RunSample {
    let bridge = DirectBridge::default();

    // Seed a realistic ring buffer so tail/persisted reads do real work.
    let _ = bridge.dispatch(BridgeCommand::DiagnosticLogForward {
        entries: (0..25)
            .map(|idx| FrontendLogEntry {
                level: "info".to_owned(),
                source: "bench".to_owned(),
                message: format!("diagnostic warmup entry #{idx}"),
                at_ms: 1_700_000_000_000 + idx as u64,
            })
            .collect(),
    });

    // 1. Direct Rust bridge command round-trip latency.
    let mut direct_cmd_us = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let cmd = bench_command(i);
        let start = Instant::now();
        let resp = bridge.dispatch(cmd);
        let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        let _ = black_box(resp);
        direct_cmd_us.push(elapsed_us);
    }

    // 2. Tauri-equivalent JSON IPC baseline command round-trip latency:
    //    caller serializes `{ id, cmd, args }` -> backend parses JSON + routes
    //    string command + runs handler + serializes JSON response -> caller
    //    deserializes JSON response envelope.
    let mut tauri_cmd_us = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let (cmd_name, args_value) = bench_json_command(i);
        let start = Instant::now();
        let request_json = serde_json::to_string(&serde_json::json!({
            "id": i as u64 + 1,
            "cmd": cmd_name,
            "args": args_value,
        }))
        .expect("serialize request");
        let reply_json = bridge.dispatch_wry_ipc(&request_json);
        let decoded: serde_json::Value =
            serde_json::from_str(&reply_json).expect("deserialize reply");
        let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        let _ = black_box(decoded);
        tauri_cmd_us.push(elapsed_us);
    }

    // 3. Direct Rust typed event channel latency.
    let seen = Arc::new(AtomicU64::new(0));
    let seen_clone = Arc::clone(&seen);
    let sub_id = bridge.subscribe(Arc::new(move |event| {
        if let BridgeEvent::HostLoadPulse(pulse) = event {
            seen_clone.fetch_add(pulse.seq, Ordering::Relaxed);
        } else {
            seen_clone.fetch_add(1, Ordering::Relaxed);
        }
    }));

    let mut direct_event_us = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let event = bench_event(i as u64 + 1);
        let start = Instant::now();
        let delivered = bridge.emit(&event);
        let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        let _ = black_box(delivered);
        direct_event_us.push(elapsed_us);
    }

    // 4. Tauri-equivalent JSON event dispatch baseline:
    //    serialize event payload once -> frame JS/IPC delivery message -> parse
    //    on subscriber side.
    let mut tauri_event_us = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let event = bench_event(i as u64 + 1);
        let start = Instant::now();
        let payload_json = event.payload_json().expect("payload json");
        let script = format_event_push_script_from_json(event.channel(), &payload_json)
            .expect("format event");
        let decoded: serde_json::Value =
            serde_json::from_str(&payload_json).expect("decode event payload");
        let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        let _ = black_box((script, decoded));
        tauri_event_us.push(elapsed_us);
    }

    // 5. Measure peak resident memory and idle CPU% while bridge + subscriber stay live.
    let peak_rss_mib = read_peak_rss_mib();
    let idle_cpu_pct = measure_idle_cpu_pct(Duration::from_millis(idle_window_ms));

    bridge.unsubscribe(sub_id);
    let _ = black_box(seen.load(Ordering::Relaxed));

    let (direct_cmd_p50_us, direct_cmd_p95_us) = p50_p95(&mut direct_cmd_us);
    let (tauri_json_cmd_p50_us, tauri_json_cmd_p95_us) = p50_p95(&mut tauri_cmd_us);
    let (direct_event_p50_us, direct_event_p95_us) = p50_p95(&mut direct_event_us);
    let (tauri_json_event_p50_us, tauri_json_event_p95_us) = p50_p95(&mut tauri_event_us);

    RunSample {
        run_index,
        direct_cmd_p50_us: round3(direct_cmd_p50_us),
        direct_cmd_p95_us: round3(direct_cmd_p95_us),
        tauri_json_cmd_p50_us: round3(tauri_json_cmd_p50_us),
        tauri_json_cmd_p95_us: round3(tauri_json_cmd_p95_us),
        direct_event_p50_us: round3(direct_event_p50_us),
        direct_event_p95_us: round3(direct_event_p95_us),
        tauri_json_event_p50_us: round3(tauri_json_event_p50_us),
        tauri_json_event_p95_us: round3(tauri_json_event_p95_us),
        peak_rss_mib: round3(peak_rss_mib),
        idle_cpu_pct: round3(idle_cpu_pct),
    }
}

fn bench_command(index: usize) -> BridgeCommand {
    match index % 6 {
        0 => BridgeCommand::HostPlatform,
        1 => BridgeCommand::GetAccessibilityDisplay,
        2 => BridgeCommand::DiagnosticLogTail {
            max_lines: Some(16),
        },
        3 => BridgeCommand::DiagnosticLogFiles,
        4 => BridgeCommand::DaemonStatus,
        _ => BridgeCommand::IdleMemorySettingsSave {
            settings: IdleMemorySettings {
                mode: if index % 12 == 5 {
                    IdleMemoryMode::Balanced
                } else {
                    IdleMemoryMode::Aggressive
                },
            },
        },
    }
}

fn bench_json_command(index: usize) -> (&'static str, serde_json::Value) {
    match index % 6 {
        0 => ("cmd_host_platform", serde_json::Value::Null),
        1 => ("cmd_get_accessibility_display", serde_json::Value::Null),
        2 => (
            "cmd_diagnostic_log_tail",
            serde_json::json!({ "maxLines": 16 }),
        ),
        3 => ("cmd_diagnostic_log_files", serde_json::Value::Null),
        4 => ("cmd_daemon_status", serde_json::Value::Null),
        _ => (
            "cmd_idle_memory_settings_save",
            serde_json::json!({
                "settings": {
                    "mode": if index % 12 == 5 { "balanced" } else { "aggressive" }
                }
            }),
        ),
    }
}

fn bench_event(seq: u64) -> BridgeEvent {
    if seq.is_multiple_of(2) {
        BridgeEvent::HostLoadPulse(HostLoadPulseEvent {
            state: "fresh".to_owned(),
            pressure: "normal".to_owned(),
            level: Some("normal".to_owned()),
            age_ms: Some(10),
            enabled: true,
            compressor_thrash: false,
            cpu_pct: Some(12.4),
            mem_used_bytes: Some(4_294_967_296),
            mem_total_bytes: Some(17_179_869_184),
            seq,
        })
    } else {
        BridgeEvent::AccessibilityDisplayChanged(AccessibilityDisplay {
            reduce_transparency: Transparency::Standard,
            reason: None,
            seq,
        })
    }
}

fn collect_metric(samples: &[RunSample], pick: impl Fn(&RunSample) -> f64) -> Vec<f64> {
    samples.iter().map(pick).collect()
}

fn p50_p95(values: &mut [f64]) -> (f64, f64) {
    values.sort_by(f64::total_cmp);
    (
        percentile_sorted(values, 0.50),
        percentile_sorted(values, 0.95),
    )
}

/// Computes `min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max` using linear
/// interpolation over sorted values.
#[must_use]
pub fn compute_spread(raw: &[f64]) -> SpreadStats {
    assert!(!raw.is_empty(), "spread requires at least one sample");
    let mut sorted = raw.to_vec();
    sorted.sort_by(f64::total_cmp);
    let min = sorted[0];
    let max = *sorted.last().expect("non-empty");
    let p25 = percentile_sorted(&sorted, 0.25);
    let median = percentile_sorted(&sorted, 0.50);
    let p75 = percentile_sorted(&sorted, 0.75);
    let p95 = percentile_sorted(&sorted, 0.95);
    let iqr = p75 - p25;
    SpreadStats {
        min: round3(min),
        p25: round3(p25),
        median: round3(median),
        p75: round3(p75),
        iqr: round3(iqr),
        p95: round3(p95),
        max: round3(max),
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

fn safe_ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator <= f64::EPSILON {
        0.0
    } else {
        round3(numerator / denominator)
    }
}

fn round3(value: f64) -> f64 {
    (value * 1_000.0).round() / 1_000.0
}

const fn peak_rss_metric_source() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "peak_rss_vm_hwm"
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        "peak_rss_ru_maxrss"
    }
    #[cfg(not(unix))]
    {
        "unsupported"
    }
}

#[cfg(target_os = "linux")]
fn read_peak_rss_mib() -> f64 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        // Read `VmHWM` (peak resident set size) so Linux and macOS/BSD (`ru_maxrss`)
        // report the same peak-RSS metric.
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<f64>() {
                        return kb / 1024.0;
                    }
                }
            }
        }
    }
    0.0
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_peak_rss_mib() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` writes into a valid `rusage` struct for `RUSAGE_SELF`.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if rc != 0 {
        return 0.0;
    }
    // SAFETY: initialized when `getrusage` returns 0.
    let usage = unsafe { usage.assume_init() };
    #[cfg(target_os = "macos")]
    {
        usage.ru_maxrss as f64 / (1024.0 * 1024.0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        usage.ru_maxrss as f64 / 1024.0
    }
}

#[cfg(not(unix))]
fn read_peak_rss_mib() -> f64 {
    0.0
}

#[cfg(unix)]
fn process_cpu_seconds() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` writes into a valid `rusage` struct for `RUSAGE_SELF`.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if rc != 0 {
        return 0.0;
    }
    // SAFETY: initialized when `getrusage` returns 0.
    let usage = unsafe { usage.assume_init() };
    let user = usage.ru_utime.tv_sec as f64 + (usage.ru_utime.tv_usec as f64 / 1_000_000.0);
    let sys = usage.ru_stime.tv_sec as f64 + (usage.ru_stime.tv_usec as f64 / 1_000_000.0);
    user + sys
}

#[cfg(not(unix))]
fn process_cpu_seconds() -> f64 {
    0.0
}

fn measure_idle_cpu_pct(window: Duration) -> f64 {
    if window.is_zero() {
        return 0.0;
    }
    let cpu_before = process_cpu_seconds();
    let wall_before = Instant::now();
    std::thread::sleep(window);
    let wall_secs = wall_before.elapsed().as_secs_f64();
    let cpu_after = process_cpu_seconds();
    if wall_secs <= f64::EPSILON {
        return 0.0;
    }
    ((cpu_after - cpu_before).max(0.0) / wall_secs) * 100.0
}

/// Ensures `BridgeResponse` stays referenced for clippy/dead-code hygiene when
/// callers inspect direct dispatch outputs.
#[must_use]
pub fn is_valid_response(resp: &Result<BridgeResponse, crate::bridge::BridgeError>) -> bool {
    resp.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_spread_calculates_exact_quartiles_and_iqr() {
        let spread = compute_spread(&[10.0, 2.0, 8.0, 4.0, 6.0, 12.0, 14.0]);
        assert_eq!(spread.min, 2.0);
        assert_eq!(spread.p25, 5.0);
        assert_eq!(spread.median, 8.0);
        assert_eq!(spread.p75, 11.0);
        assert_eq!(spread.iqr, 6.0);
        assert_eq!(spread.max, 14.0);
        assert!(spread.p95 >= spread.p75 && spread.p95 <= spread.max);
    }

    #[test]
    fn benchmark_harness_runs_repeated_rounds_with_valid_spread() {
        let report = run_bridge_benchmark(BenchConfig {
            runs: 3,
            iterations: 200,
            idle_window_ms: 10,
        });
        assert_eq!(report.runs, 3);
        assert_eq!(report.samples.len(), 3);
        assert!(report.summary.direct_cmd_p50_us.median > 0.0);
        assert!(report.summary.tauri_json_cmd_p50_us.median > 0.0);
        assert!(report.summary.cmd_p50_speedup_ratio > 1.0);
        assert!(report.summary.event_p50_speedup_ratio > 1.0);
    }
}
