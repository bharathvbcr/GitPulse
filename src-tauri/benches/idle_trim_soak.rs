//! Post-wave idle CPU, memory, and hibernation soak benchmark.
//!
//! Drives a multi-tab repository workload (populating `engine::ref_cache` and
//! `docs::vault_cache` across multiple synthetic repositories), triggers
//! `idle_trim::run_idle_trim_core` (the exact eviction & allocator-trim path
//! invoked by `run_idle_trim` on hibernation), verifies eviction counters, and
//! measures pre-hibernation vs post-hibernation RSS and idle CPU across a
//! configurable soak window (`WAYLODE_SOAK_WINDOW_MS`, default 250 ms in
//! smoke mode / 1000 ms in full mode).
//!
//! Emits schema-1 JSON through `benches/common/mod.rs` with interleaved A/B
//! rounds, min-of-N, p50, p95, spread_ns, and noise-floor metadata.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::RefScope;
use waylode_lib::idle_trim::run_idle_trim_core;

const TAB_COUNT: usize = 6;

fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let pages: u64 = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
            return pages.saturating_mul(page_size);
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            #[cfg(target_os = "macos")]
            {
                return usage.ru_maxrss as u64;
            }
            #[cfg(not(target_os = "macos"))]
            {
                return (usage.ru_maxrss as u64).saturating_mul(1024);
            }
        }
        0
    }
}

fn self_cpu_us() -> u64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return 0;
    }
    let user = (usage.ru_utime.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add(usage.ru_utime.tv_usec as u64);
    let sys = (usage.ru_stime.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add(usage.ru_stime.tv_usec as u64);
    user.saturating_add(sys)
}

fn build_tab_repo(root: &std::path::Path, idx: usize) -> PathBuf {
    let dir = root.join(format!("tab-{idx}"));
    std::fs::create_dir_all(dir.join("docs")).expect("create tab repo");
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.name", "Bench"]);
    git(&dir, &["config", "user.email", "bench@example.com"]);
    for n in 0..8 {
        std::fs::write(
            dir.join("docs").join(format!("note-{n}.md")),
            format!("# Tab {idx} Note {n}\n\n{}\n", "lorem ipsum ".repeat(64)),
        )
        .expect("write doc");
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "initial docs"]);
    trust_repo(&dir);
    dir
}

fn warm_multi_tab_caches(repos: &[String]) {
    for repo in repos {
        let _ = GitReader::read_commit_history_paged(repo, 0, 50, None, None, RefScope::Named)
            .expect("warm ref_cache history");
        let _ = waylode_lib::docs::refresh(repo).expect("warm docs vault_cache");
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("idle_trim_soak");
    let soak_ms: u64 = std::env::var("WAYLODE_SOAK_WINDOW_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if report.opts.smoke { 150 } else { 500 });
    let soak = Duration::from_millis(soak_ms);

    let temp = tempfile::tempdir().expect("temp dir");
    let repos: Vec<String> = (0..TAB_COUNT)
        .map(|i| {
            build_tab_repo(temp.path(), i)
                .to_str()
                .expect("utf-8")
                .to_string()
        })
        .collect();

    // Measure null A/A sleep jitter as explicit noise floor.
    let noise_cases = vec![
        Case::new("noise_floor null A (idle window)", || {
            let start = Instant::now();
            std::thread::sleep(Duration::from_millis(20));
            Sample::default()
                .elapsed(start.elapsed())
                .counter("tabs", TAB_COUNT as u64)
        })
        .ungated(),
        Case::new("noise_floor null B (idle window)", || {
            let start = Instant::now();
            std::thread::sleep(Duration::from_millis(20));
            Sample::default()
                .elapsed(start.elapsed())
                .counter("tabs", TAB_COUNT as u64)
        })
        .ungated(),
    ];
    let noise_rows = interleave(noise_cases, report.opts.samples(5), report.opts.warmup(1));
    let noise_floor_ns = noise_rows[0]
        .min()
        .as_nanos()
        .abs_diff(noise_rows[1].min().as_nanos()) as f64;
    report.extend(noise_rows);

    let repos_pre = repos.clone();
    let repos_post = repos.clone();

    let cases = vec![
        Case::new("pre_hibernation multi_tab_active", move || {
            warm_multi_tab_caches(&repos_pre);
            let rss_before = current_rss_bytes();
            let cpu_before = self_cpu_us();
            let started = Instant::now();
            std::thread::sleep(soak);
            let elapsed = started.elapsed();
            let cpu_delta_us = self_cpu_us().saturating_sub(cpu_before);
            let idle_cpu_pct = if elapsed.as_micros() > 0 {
                (cpu_delta_us as f64 / elapsed.as_micros() as f64) * 100.0
            } else {
                0.0
            };
            Sample::default()
                .elapsed(elapsed)
                .counter("tabs", TAB_COUNT as u64)
                .metric("rss_bytes", rss_before as f64)
                .metric("idle_cpu_pct", idle_cpu_pct)
                .metric("noise_floor_ns", noise_floor_ns)
                .metric("ab_interleaved", 1.0)
        })
        .ungated(),
        Case::new("post_hibernation run_idle_trim", move || {
            warm_multi_tab_caches(&repos_post);
            let rss_before = current_rss_bytes();
            let trim_start = Instant::now();
            let trim_report = run_idle_trim_core(None);
            let trim_elapsed = trim_start.elapsed();
            assert!(
                trim_report.docs_vault_evicted >= TAB_COUNT,
                "expected docs_vault_evicted >= {TAB_COUNT}, got {}",
                trim_report.docs_vault_evicted
            );
            assert!(
                trim_report.os_allocator_trimmed,
                "expected os_allocator_trimmed=true on Linux/macOS"
            );
            let cpu_before = self_cpu_us();
            let soak_start = Instant::now();
            std::thread::sleep(soak);
            let soak_elapsed = soak_start.elapsed();
            let cpu_delta_us = self_cpu_us().saturating_sub(cpu_before);
            let rss_after = current_rss_bytes();
            let idle_cpu_pct = if soak_elapsed.as_micros() > 0 {
                (cpu_delta_us as f64 / soak_elapsed.as_micros() as f64) * 100.0
            } else {
                0.0
            };
            Sample::default()
                .elapsed(trim_elapsed)
                .counter("tabs", TAB_COUNT as u64)
                .counter("docs_vault_evicted", trim_report.docs_vault_evicted as u64)
                .counter(
                    "os_allocator_trimmed",
                    u64::from(trim_report.os_allocator_trimmed),
                )
                .metric("ref_cache_evicted", trim_report.ref_cache_evicted as f64)
                .metric("sqlite_trimmed", trim_report.sqlite_trimmed as f64)
                .metric("rss_before_bytes", rss_before as f64)
                .metric("rss_after_bytes", rss_after as f64)
                .metric("rss_delta_bytes", rss_after as f64 - rss_before as f64)
                .metric("idle_cpu_pct", idle_cpu_pct)
                .metric("noise_floor_ns", noise_floor_ns)
                .metric("ab_interleaved", 1.0)
        })
        .ungated(),
    ];

    let rows = interleave(cases, report.opts.samples(5), report.opts.warmup(1));
    report.note(format!(
        "idle_trim_soak: {TAB_COUNT} tabs warmed then trimmed via idle_trim::run_idle_trim_core, soak_window_ms={soak_ms}, noise_floor_ns={noise_floor_ns:.0}"
    ));
    report.extend(rows);
    report.finish();
}
