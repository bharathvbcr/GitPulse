//! Stage 1 parity benchmarks and structured gate report generator.
//!
//! Collects repeatable local measurements on `waylode-vt` (throughput,
//! scrollback, search, selection, Unicode/CJK) alongside the IME and AccessKit
//! parity checks so developers can run the same gate on macOS, Windows, and Linux.

use serde::{Deserialize, Serialize};
use std::time::Instant;
use waylode_vt::VtCore;

use crate::a11y_harness::build_a11y_parity_checks;
use crate::ime_harness::{CheckStatus, ParityCheckResult, run_ime_parity_checks};

/// Repeatable microbenchmark metrics for the Stage 1 `waylode-vt` core.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VtBenchmarkMetrics {
    pub feed_bytes: usize,
    pub feed_elapsed_us: u128,
    pub feed_mib_per_sec: f64,
    pub scrollback_lines_recorded: usize,
    pub search_elapsed_us: u128,
    pub search_matches: usize,
    pub unicode_cjk_emoji_ok: bool,
}

/// Complete Stage 1 parity gate snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stage1ParityReport {
    pub gpui_version: String,
    pub rust_edition: String,
    pub host_os: String,
    pub host_arch: String,
    pub benchmarks: VtBenchmarkMetrics,
    pub checks: Vec<ParityCheckResult>,
}

/// Runs deterministic `waylode-vt` microbenchmarks (scrollback, throughput,
/// search, and Unicode/CJK/emoji preservation).
pub fn run_vt_benchmarks() -> VtBenchmarkMetrics {
    let mut vt = VtCore::new(40, 120, 10_000);

    // Build a realistic 10,000-line ANSI + Unicode payload (~900 KiB).
    let mut payload = Vec::with_capacity(1_024 * 1024);
    for i in 0..10_000usize {
        if i % 500 == 0 {
            payload.extend_from_slice(
                format!(
                    "\x1b[32m[{i:05}]\x1b[0m \x1b[1mwaylode-stage1\x1b[0m 日本語テスト 🚀 match-needle\r\n"
                )
                .as_bytes(),
            );
        } else {
            payload.extend_from_slice(
                format!(
                    "\x1b[90m[{i:05}]\x1b[0m compiling crate item_{i:05} status=ok elapsed=1.2ms\r\n"
                )
                .as_bytes(),
            );
        }
    }

    let t0 = Instant::now();
    vt.feed(&payload);
    let feed_elapsed = t0.elapsed();
    let feed_elapsed_us = feed_elapsed.as_micros().max(1);
    let feed_mib_per_sec =
        (payload.len() as f64 / (1024.0 * 1024.0)) / (feed_elapsed_us as f64 / 1_000_000.0);

    let lines = vt.logical_lines();
    let scrollback_lines_recorded = lines.len();

    let s0 = Instant::now();
    let search_matches = lines
        .iter()
        .filter(|line| line.contains("match-needle"))
        .count();
    let search_elapsed_us = s0.elapsed().as_micros();

    let unicode_cjk_emoji_ok = lines
        .iter()
        .any(|line| line.contains("日本語テスト") && line.contains('🚀'));

    VtBenchmarkMetrics {
        feed_bytes: payload.len(),
        feed_elapsed_us,
        feed_mib_per_sec,
        scrollback_lines_recorded,
        search_elapsed_us,
        search_matches,
        unicode_cjk_emoji_ok,
    }
}

/// Builds the full Stage 1 parity report.
pub fn generate_stage1_report() -> Stage1ParityReport {
    let benchmarks = run_vt_benchmarks();
    let mut checks = run_ime_parity_checks();
    // Local A11ySubtreeBuilder & stable IDs pass; upstream gpui#274 and gpui#200
    // (plus platform adapter bugs gpui#201, #224, #223) remain explicit Fail.
    checks.extend(build_a11y_parity_checks(true, true, false, false));

    Stage1ParityReport {
        gpui_version: "=0.3.0".to_string(),
        rust_edition: "2024".to_string(),
        host_os: std::env::consts::OS.to_string(),
        host_arch: std::env::consts::ARCH.to_string(),
        benchmarks,
        checks,
    }
}

/// Renders the parity report as concise Markdown for developer terminal output.
pub fn render_markdown(report: &Stage1ParityReport) -> String {
    let passed = report
        .checks
        .iter()
        .filter(|c| c.status == CheckStatus::Pass)
        .count();
    let failed = report.checks.len() - passed;

    let mut out = String::new();
    out.push_str("# Waylode GPUI Stage 1 Parity Gate Run\n\n");
    out.push_str(&format!(
        "- Host: `{}-{}` | GPUI: `{}` | Rust edition: `{}`\n",
        report.host_os, report.host_arch, report.gpui_version, report.rust_edition
    ));
    out.push_str(&format!(
        "- Checks: **{} passed**, **{} failed** (upstream defects explicitly recorded, never waived)\n",
        passed, failed
    ));
    out.push_str(&format!(
        "- `waylode-vt` feed: {} bytes in {} us ({:.1} MiB/s), {} logical lines, search {} matches in {} us, Unicode CJK+emoji={}\n\n",
        report.benchmarks.feed_bytes,
        report.benchmarks.feed_elapsed_us,
        report.benchmarks.feed_mib_per_sec,
        report.benchmarks.scrollback_lines_recorded,
        report.benchmarks.search_matches,
        report.benchmarks.search_elapsed_us,
        report.benchmarks.unicode_cjk_emoji_ok
    ));

    out.push_str("| Check | Category | Platform | Status | Upstream Issue |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for c in &report.checks {
        let status = match c.status {
            CheckStatus::Pass => "PASS",
            CheckStatus::Fail => "FAIL",
        };
        let issue = c.upstream_issue.as_deref().unwrap_or("—");
        out.push_str(&format!(
            "| `{}` | {} | {:?} | **{}** | {} |\n",
            c.id, c.category, c.platform, status, issue
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmarks_verify_scrollback_search_and_unicode() {
        let metrics = run_vt_benchmarks();
        assert!(metrics.scrollback_lines_recorded >= 10_000);
        assert_eq!(metrics.search_matches, 20);
        assert!(metrics.unicode_cjk_emoji_ok);
    }

    #[test]
    fn report_contains_all_eight_upstream_issues() {
        let report = generate_stage1_report();
        let md = render_markdown(&report);
        for issue in [
            "issues/274",
            "issues/200",
            "issues/201",
            "issues/224",
            "issues/223",
            "issues/109",
            "issues/73",
            "issues/67",
        ] {
            assert!(md.contains(issue), "report must include {issue}");
        }
    }
}
