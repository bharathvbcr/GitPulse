//! Live benchmark instrumentation for frame time, keystroke-to-paint latency,
//! resident memory (RSS), and idle CPU across repeated agent runs.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Summary distribution statistics for repeated benchmark runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpreadStats {
    pub samples: usize,
    pub min: f64,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
    pub spread: f64,
}

impl SpreadStats {
    /// Computes min, median, p95, max, and spread (`max - min`) over `values`.
    pub fn from_samples(values: &[f64]) -> Self {
        if values.is_empty() {
            return Self {
                samples: 0,
                min: 0.0,
                median: 0.0,
                p95: 0.0,
                max: 0.0,
                spread: 0.0,
            };
        }
        let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        if sorted.is_empty() {
            return Self {
                samples: 0,
                min: 0.0,
                median: 0.0,
                p95: 0.0,
                max: 0.0,
                spread: 0.0,
            };
        }
        let n = sorted.len();
        let min = sorted[0];
        let max = sorted[n - 1];
        let median = if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
        };
        let p95_idx = ((n as f64) * 0.95).ceil() as usize;
        let p95 = sorted[p95_idx.saturating_sub(1).min(n - 1)];
        Self {
            samples: n,
            min,
            median,
            p95,
            max,
            spread: max - min,
        }
    }
}

/// Metrics captured for a single live agent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSnapshot {
    pub run_index: usize,
    pub bytes_processed: usize,
    pub frame_time_ms: SpreadStats,
    pub input_latency_ms: SpreadStats,
    pub rss_mib: f64,
    pub idle_cpu_pct: f64,
}

/// Aggregate benchmark report across `N` repeated runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkReport {
    pub engine: String,
    pub gpui_version: String,
    pub protocol: u32,
    pub runs: Vec<RunSnapshot>,
    pub frame_time_ms: SpreadStats,
    pub input_latency_ms: SpreadStats,
    pub rss_mib: SpreadStats,
    pub idle_cpu_pct: SpreadStats,
}

impl BenchmarkReport {
    /// Aggregates per-run snapshots into an overall spread report.
    pub fn from_runs(runs: Vec<RunSnapshot>) -> Self {
        let all_frames: Vec<f64> = runs.iter().map(|r| r.frame_time_ms.median).collect();
        let all_inputs: Vec<f64> = runs.iter().map(|r| r.input_latency_ms.median).collect();
        let all_rss: Vec<f64> = runs.iter().map(|r| r.rss_mib).collect();
        let all_cpu: Vec<f64> = runs.iter().map(|r| r.idle_cpu_pct).collect();

        Self {
            engine: "waylode-gpui-term".to_owned(),
            gpui_version: "0.3.0".to_owned(),
            protocol: crate::ptyd_client::PROTOCOL,
            runs,
            frame_time_ms: SpreadStats::from_samples(&all_frames),
            input_latency_ms: SpreadStats::from_samples(&all_inputs),
            rss_mib: SpreadStats::from_samples(&all_rss),
            idle_cpu_pct: SpreadStats::from_samples(&all_cpu),
        }
    }

    /// Formats a Markdown table summarizing min, median, p95, max, and spread.
    pub fn to_markdown_table(&self) -> String {
        let mut out = String::new();
        out.push_str("| Metric | Runs | Min | Median | P95 | Max | Spread |\n");
        out.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
        for (label, stats) in [
            ("Frame time (ms)", &self.frame_time_ms),
            ("Input latency (ms)", &self.input_latency_ms),
            ("Resident memory (MiB)", &self.rss_mib),
            ("Idle CPU (%)", &self.idle_cpu_pct),
        ] {
            out.push_str(&format!(
                "| {label} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
                stats.samples, stats.min, stats.median, stats.p95, stats.max, stats.spread
            ));
        }
        out
    }
}

/// Live per-view telemetry collector used during interactive and headless runs.
#[derive(Debug, Default)]
pub struct BenchTelemetry {
    frame_times_ms: Vec<f64>,
    input_latencies_ms: Vec<f64>,
    pending_keystroke_at: Option<Instant>,
    bytes_processed: usize,
}

impl BenchTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the timestamp when a user keystroke is dispatched to `waylode-ptyd`.
    pub fn mark_keystroke(&mut self) {
        self.pending_keystroke_at = Some(Instant::now());
    }

    /// Records a completed frame paint duration and resolves any pending keystroke latency.
    pub fn record_frame(&mut self, paint_duration: Duration) {
        self.frame_times_ms
            .push(paint_duration.as_secs_f64() * 1000.0);
        if let Some(sent_at) = self.pending_keystroke_at.take() {
            self.input_latencies_ms
                .push(sent_at.elapsed().as_secs_f64() * 1000.0);
        }
    }

    /// Records an explicit keystroke-to-echo-paint latency sample.
    pub fn record_input_latency(&mut self, latency: Duration) {
        self.input_latencies_ms.push(latency.as_secs_f64() * 1000.0);
    }

    pub fn add_bytes(&mut self, n: usize) {
        self.bytes_processed += n;
    }

    pub fn frame_stats(&self) -> SpreadStats {
        SpreadStats::from_samples(&self.frame_times_ms)
    }

    pub fn input_latency_stats(&self) -> SpreadStats {
        SpreadStats::from_samples(&self.input_latencies_ms)
    }

    pub fn snapshot(&self, run_index: usize, idle_cpu_pct: f64) -> RunSnapshot {
        RunSnapshot {
            run_index,
            bytes_processed: self.bytes_processed,
            frame_time_ms: self.frame_stats(),
            input_latency_ms: self.input_latency_stats(),
            rss_mib: current_rss_mib(),
            idle_cpu_pct,
        }
    }
}

/// Reads the current process resident set size (RSS) in MiB.
pub fn current_rss_mib() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<f64>().ok())
                    {
                        return kb / 1024.0;
                    }
                }
            }
        }
        0.0
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            #[cfg(target_os = "macos")]
            {
                return (usage.ru_maxrss as f64) / (1024.0 * 1024.0);
            }
            #[cfg(not(target_os = "macos"))]
            {
                return (usage.ru_maxrss as f64) / 1024.0;
            }
        }
        0.0
    }
    #[cfg(not(unix))]
    {
        0.0
    }
}

/// Returns total process CPU time (user + system) in seconds.
pub fn process_cpu_seconds() -> f64 {
    #[cfg(unix)]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            let user = usage.ru_utime.tv_sec as f64 + (usage.ru_utime.tv_usec as f64) / 1_000_000.0;
            let sys = usage.ru_stime.tv_sec as f64 + (usage.ru_stime.tv_usec as f64) / 1_000_000.0;
            return user + sys;
        }
        0.0
    }
    #[cfg(not(unix))]
    {
        0.0
    }
}

/// Measures idle CPU percentage over `window` by sampling process CPU time before and after sleep.
pub fn measure_idle_cpu_pct(window: Duration) -> f64 {
    let cpu_before = process_cpu_seconds();
    let wall_before = Instant::now();
    std::thread::sleep(window);
    let wall = wall_before.elapsed().as_secs_f64();
    let cpu_delta = (process_cpu_seconds() - cpu_before).max(0.0);
    if wall <= 0.0 {
        0.0
    } else {
        (cpu_delta / wall) * 100.0
    }
}
