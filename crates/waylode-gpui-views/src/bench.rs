// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repeated-run headless GPUI view benchmark (`--bench-view --runs N`).
//!
//! Measures real GPUI `TestAppContext` + `VisualTestContext` layout/render and
//! state-update frame timings for [`LappiSettingsView`], resident memory (RSS
//! MiB), and idle CPU (%) across `N >= 7` repeated runs, reporting full spread
//! (`min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Focusable, TestAppContext, VisualTestContext};
use serde::Serialize;

use crate::lappi_settings::{
    bind_keys, FocusNext, InMemoryLappiBackend, LappiBackend, LappiSettings, LappiSettingsView,
    LappiViewState, StoreStatus, ToggleFocused,
};

/// Number of state-update frames measured inside each repeated run.
const UPDATES_PER_RUN: usize = 25;
/// Quiet idle window sampled per run to measure idle CPU (%).
const IDLE_WINDOW: Duration = Duration::from_millis(80);

/// Summary distribution with full spread statistics.
#[derive(Debug, Clone, Serialize)]
pub struct SpreadStats {
    pub min: f64,
    pub p25: f64,
    pub median: f64,
    pub p50: f64,
    pub p75: f64,
    pub iqr: f64,
    pub p95: f64,
    pub max: f64,
}

/// Metrics captured for a single benchmark run.
#[derive(Debug, Clone, Serialize)]
pub struct SingleRunSample {
    pub run: usize,
    pub initial_render_ms: f64,
    pub state_update_frame_p50_ms: f64,
    pub state_update_frame_p95_ms: f64,
    pub rss_mib: Option<f64>,
    pub peak_rss_mib: Option<f64>,
    pub idle_cpu_pct: f64,
}

/// Complete Stage 3 benchmark report written to JSON and Markdown.
#[derive(Debug, Clone, Serialize)]
pub struct ViewBenchReport {
    pub view: String,
    pub gpui_version: String,
    pub platform: String,
    pub harness: String,
    pub runs: usize,
    pub updates_per_run: usize,
    pub idle_window_ms: u64,
    pub initial_render_ms: SpreadStats,
    pub state_update_frame_ms: SpreadStats,
    pub rss_mib: Option<SpreadStats>,
    pub peak_rss_mib: Option<SpreadStats>,
    pub idle_cpu_pct: SpreadStats,
    pub samples: Vec<SingleRunSample>,
}

/// Computes linear-interpolated percentile `p` in `[0.0, 100.0]` on a sorted slice.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    assert!(!sorted.is_empty(), "percentile requires non-empty samples");
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = (p / 100.0) * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Computes full spread (`min`, `p25`, `median`/`p50`, `p75`, `iqr`, `p95`, `max`).
pub fn compute_spread(values: &[f64]) -> SpreadStats {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let min = *sorted.first().unwrap_or(&0.0);
    let max = *sorted.last().unwrap_or(&0.0);
    let p25 = percentile(&sorted, 25.0);
    let median = percentile(&sorted, 50.0);
    let p75 = percentile(&sorted, 75.0);
    let p95 = percentile(&sorted, 95.0);
    let iqr = p75 - p25;
    SpreadStats {
        min: round4(min),
        p25: round4(p25),
        median: round4(median),
        p50: round4(median),
        p75: round4(p75),
        iqr: round4(iqr),
        p95: round4(p95),
        max: round4(max),
    }
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Reads current process resident set size (RSS) in MiB when supported by the OS.
///
/// Returns `None` on platforms without a current-RSS reader rather than
/// substituting peak RSS (`ru_maxrss`), which is reported separately by
/// [`peak_rss_mib`].
pub fn current_rss_mib() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb_str) = rest.split_whitespace().next() {
                        if let Ok(kb) = kb_str.parse::<f64>() {
                            return Some(kb / 1024.0);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Reads process peak resident set size (`ru_maxrss`) in MiB on Unix platforms.
pub fn peak_rss_mib() -> Option<f64> {
    #[cfg(unix)]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            #[cfg(target_os = "macos")]
            {
                return Some(usage.ru_maxrss as f64 / (1024.0 * 1024.0));
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Some(usage.ru_maxrss as f64 / 1024.0);
            }
        }
    }
    None
}

/// Returns total process CPU time (user + system) in seconds.
fn process_cpu_seconds() -> f64 {
    #[cfg(unix)]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            let user = usage.ru_utime.tv_sec as f64 + usage.ru_utime.tv_usec as f64 / 1_000_000.0;
            let sys = usage.ru_stime.tv_sec as f64 + usage.ru_stime.tv_usec as f64 / 1_000_000.0;
            return user + sys;
        }
    }
    0.0
}

fn sample_view_state() -> LappiViewState {
    LappiViewState {
        settings: LappiSettings::default(),
        collect_forced_off: true,
        socket: Some("/tmp/waylode-lappi.sock".to_string()),
        socket_available: true,
        store: Some(StoreStatus {
            dir: "/tmp/Lappi/heldout/caller-records".to_string(),
            written: 42,
            dropped: 0,
            stopped: None,
            last_error: None,
        }),
        transport_supported: true,
    }
}

/// Executes `runs` repeated headless GPUI benchmark runs for [`LappiSettingsView`].
pub fn run_view_benchmark(runs: usize) -> ViewBenchReport {
    let runs = runs.max(1);
    let mut samples = Vec::with_capacity(runs);
    let mut all_initial_ms = Vec::with_capacity(runs);
    let mut all_update_frames_ms = Vec::with_capacity(runs * UPDATES_PER_RUN);
    let mut all_rss_mib = Vec::with_capacity(runs);
    let mut all_peak_rss_mib = Vec::with_capacity(runs);
    let mut all_idle_cpu_pct = Vec::with_capacity(runs);

    for run_idx in 1..=runs {
        let (initial_ms, frame_times_ms, rss_mib, peak_rss_mib, idle_cpu_pct) =
            run_single_iteration(run_idx);
        let run_update_spread = compute_spread(&frame_times_ms);

        all_initial_ms.push(initial_ms);
        all_update_frames_ms.extend_from_slice(&frame_times_ms);
        if let Some(rss) = rss_mib {
            all_rss_mib.push(rss);
        }
        if let Some(peak) = peak_rss_mib {
            all_peak_rss_mib.push(peak);
        }
        all_idle_cpu_pct.push(idle_cpu_pct);

        samples.push(SingleRunSample {
            run: run_idx,
            initial_render_ms: round4(initial_ms),
            state_update_frame_p50_ms: run_update_spread.p50,
            state_update_frame_p95_ms: run_update_spread.p95,
            rss_mib: rss_mib.map(round4),
            peak_rss_mib: peak_rss_mib.map(round4),
            idle_cpu_pct: round4(idle_cpu_pct),
        });
    }

    ViewBenchReport {
        view: "LappiSettingsView".to_string(),
        gpui_version: "0.3.0".to_string(),
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        harness: "headless TestAppContext + VisualTestContext + InMemoryLappiBackend".to_string(),
        runs,
        updates_per_run: UPDATES_PER_RUN,
        idle_window_ms: IDLE_WINDOW.as_millis() as u64,
        initial_render_ms: compute_spread(&all_initial_ms),
        state_update_frame_ms: compute_spread(&all_update_frames_ms),
        rss_mib: (!all_rss_mib.is_empty()).then(|| compute_spread(&all_rss_mib)),
        peak_rss_mib: (!all_peak_rss_mib.is_empty()).then(|| compute_spread(&all_peak_rss_mib)),
        idle_cpu_pct: compute_spread(&all_idle_cpu_pct),
        samples,
    }
}

fn run_single_iteration(seed: usize) -> (f64, Vec<f64>, Option<f64>, Option<f64>, f64) {
    gpui::run_test_once(
        seed as u64,
        Box::new(move |dispatcher| {
            let mut cx = TestAppContext::build(dispatcher, None);
            cx.update(bind_keys);

            let backend: Arc<dyn LappiBackend> =
                Arc::new(InMemoryLappiBackend::new(sample_view_state()));

            // 1. Initial render/layout/paint time
            let t0 = Instant::now();
            let window = cx.add_window(|_, cx| LappiSettingsView::new(backend.clone(), cx));
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            vcx.run_until_parked();
            let initial_ms = t0.elapsed().as_secs_f64() * 1_000.0;

            let view = window.root(&mut vcx).expect("root LappiSettingsView");
            let focus = view.read_with(&vcx, |v, cx| v.focus_handle(cx));

            // 2. State-update frame time across toggles & focus changes
            let mut frame_times_ms = Vec::with_capacity(UPDATES_PER_RUN);
            for step in 0..UPDATES_PER_RUN {
                let frame_start = Instant::now();
                vcx.update(|window, cx| {
                    if step % 2 == 0 {
                        focus.dispatch_action(&ToggleFocused, window, cx);
                    } else {
                        focus.dispatch_action(&FocusNext, window, cx);
                    }
                });
                frame_times_ms.push(frame_start.elapsed().as_secs_f64() * 1_000.0);
            }

            // 3. Current RSS and peak RSS after layout & updates
            let rss_mib = current_rss_mib();
            let peak_rss_mib = peak_rss_mib();

            // 4. Idle CPU (%) over a quiet sleep window in the headless harness
            let cpu_before = process_cpu_seconds();
            let wall_before = Instant::now();
            std::thread::sleep(IDLE_WINDOW);
            let wall_secs = wall_before.elapsed().as_secs_f64().max(1e-6);
            let cpu_delta = (process_cpu_seconds() - cpu_before).max(0.0);
            let idle_cpu_pct = (cpu_delta / wall_secs) * 100.0;

            (
                initial_ms,
                frame_times_ms,
                rss_mib,
                peak_rss_mib,
                idle_cpu_pct,
            )
        }),
    )
}

/// Renders a human-readable Markdown report for `docs/perf-data/stage3-gpui-view-bench.md`.
pub fn format_markdown_report(report: &ViewBenchReport) -> String {
    let mut out = String::new();
    out.push_str("# Stage 3 Native GPUI View Benchmark (`LappiSettingsView`)\n\n");
    out.push_str(&format!(
        "- **View**: `{}` (migrated from `src/lib/components/LappiSettings.svelte`)\n",
        report.view
    ));
    out.push_str(&format!("- **GPUI version**: `{}`\n", report.gpui_version));
    out.push_str(&format!("- **Platform**: `{}`\n", report.platform));
    out.push_str(&format!("- **Harness**: `{}`\n", report.harness));
    out.push_str(&format!(
        "- **Runs**: `{}` (`{}` state-update frames/run, `{} ms` idle sleep window/run)\n",
        report.runs, report.updates_per_run, report.idle_window_ms
    ));
    out.push_str(
        "- **Command**: `cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-view --runs 7`\n\n",
    );
    out.push_str(
        "> **Scope note**: These figures measure the isolated headless GPUI benchmark harness (`TestAppContext` + `InMemoryLappiBackend`, with idle CPU sampled around `thread::sleep`) and do not represent full native desktop application resource usage.\n\n",
    );

    out.push_str("## Summary Spread\n\n");
    out.push_str("| Metric | min | p25 | median (p50) | p75 | IQR | p95 | max |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    let mut rows: Vec<(&str, &SpreadStats)> = vec![
        ("Initial render/layout (ms)", &report.initial_render_ms),
        ("State-update frame (ms)", &report.state_update_frame_ms),
    ];
    if let Some(rss) = &report.rss_mib {
        rows.push(("Current resident memory (VmRSS MiB)", rss));
    }
    if let Some(peak_rss) = &report.peak_rss_mib {
        rows.push(("Peak resident memory (ru_maxrss MiB)", peak_rss));
    }
    rows.push(("Harness idle CPU (%)", &report.idle_cpu_pct));
    for (label, s) in rows {
        out.push_str(&format!(
            "| {} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} | {:.4} |\n",
            label, s.min, s.p25, s.median, s.p75, s.iqr, s.p95, s.max
        ));
    }

    out.push_str("\n## Per-Run Samples\n\n");
    out.push_str(
        "| Run | Initial render (ms) | Update frame p50 (ms) | Update frame p95 (ms) | Current RSS (MiB) | Peak RSS (MiB) | Idle CPU (%) |\n",
    );
    out.push_str("| ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for sample in &report.samples {
        let rss_str = sample
            .rss_mib
            .map(|v| format!("{v:.4}"))
            .unwrap_or_else(|| "n/a".to_string());
        let peak_rss_str = sample
            .peak_rss_mib
            .map(|v| format!("{v:.4}"))
            .unwrap_or_else(|| "n/a".to_string());
        out.push_str(&format!(
            "| {} | {:.4} | {:.4} | {:.4} | {} | {} | {:.4} |\n",
            sample.run,
            sample.initial_render_ms,
            sample.state_update_frame_p50_ms,
            sample.state_update_frame_p95_ms,
            rss_str,
            peak_rss_str,
            sample.idle_cpu_pct
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_computes_quartiles_iqr_and_p95() {
        let s = compute_spread(&[10.0, 2.0, 8.0, 4.0, 6.0, 12.0, 14.0]);
        assert_eq!(s.min, 2.0);
        assert_eq!(s.p25, 5.0);
        assert_eq!(s.median, 8.0);
        assert_eq!(s.p50, 8.0);
        assert_eq!(s.p75, 11.0);
        assert_eq!(s.iqr, 6.0);
        assert_eq!(s.max, 14.0);
        assert!(s.p95 >= s.p75 && s.p95 <= s.max);
    }
}
