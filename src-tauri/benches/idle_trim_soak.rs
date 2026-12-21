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

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::RefScope;
use waylode_lib::idle_trim::{current_rss_bytes, run_idle_trim_core};
use waylode_lib::sysload::bench_active_workbench_runs_cached;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use waylode_lib::sysload::{OsSensor, ProcessScanner, ScanContext, Sensor};
use waylode_lib::watcher::debouncer::RepoFileWatcher;
use waylode_lib::workbench::WorkbenchState;

const TAB_COUNT: usize = 6;
const SOAK_TICKS: usize = 3;

fn emit_phase_marker(phase: &str) {
    if std::env::var_os("WAYLODE_SOAK_EMIT_MARKERS").is_some() {
        println!("WAYLODE_SOAK_PHASE={phase} pid={}", std::process::id());
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }
}

fn seed_keep_awake_db(dir: &Path) -> PathBuf {
    let db = dir.join("workbench-soak.sqlite");
    let _state = WorkbenchState::bench_for_profile(&db);
    db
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

    let workbench_db = seed_keep_awake_db(temp.path());
    let sampler_root = temp.path().to_path_buf();
    let repos_pre = repos.clone();
    let repos_post = repos.clone();
    let db_pre = workbench_db.clone();
    let sampler_root_pre = sampler_root.clone();
    let tick_interval = soak / (SOAK_TICKS as u32);

    let cases = vec![
        Case::new("pre_hibernation multi_tab_active", move || {
            warm_multi_tab_caches(&repos_pre);
            let watchers: Vec<RepoFileWatcher> = repos_pre
                .iter()
                .map(|repo| {
                    let root = Path::new(repo);
                    RepoFileWatcher::watch_repo(&root.join(".git"), Some(root), None)
                        .expect("start active repo watcher")
                })
                .collect();
            let active_watchers = watchers.len() as u64;
            emit_phase_marker("pre_hibernation");
            let rss_before = current_rss_bytes();
            let cpu_before = self_cpu_us();
            let started = Instant::now();
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let mut sensor = OsSensor::new(&sampler_root_pre);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let mut scanner = ProcessScanner::os();
            let mut sampler_ticks = 0u64;
            let mut keep_awake_polls = 0u64;
            for _ in 0..SOAK_TICKS {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    let _ = std::hint::black_box(sensor.sample());
                    let view = scanner.scan(&ScanContext::here());
                    assert!(
                        view.ok,
                        "soak host-load process scan failed: {:?}",
                        view.error
                    );
                }
                sampler_ticks += 1;
                let _ = std::hint::black_box(bench_active_workbench_runs_cached(&db_pre));
                keep_awake_polls += 1;
                std::thread::sleep(tick_interval);
            }
            let elapsed = started.elapsed();
            let cpu_delta_us = self_cpu_us().saturating_sub(cpu_before);
            drop(watchers);
            let idle_cpu_pct = if elapsed.as_micros() > 0 {
                (cpu_delta_us as f64 / elapsed.as_micros() as f64) * 100.0
            } else {
                0.0
            };
            Sample::default()
                .elapsed(elapsed)
                .counter("tabs", TAB_COUNT as u64)
                .counter("active_watchers", active_watchers)
                .counter("sampler_ticks", sampler_ticks)
                .counter("keep_awake_polls", keep_awake_polls)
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
            emit_phase_marker("post_hibernation");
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
        "idle_trim_soak: {TAB_COUNT} tabs with active watchers, {SOAK_TICKS} host-load sampler ticks & Keep-Awake polls pre-hibernation, trimmed via idle_trim::run_idle_trim_core, soak_window_ms={soak_ms}, noise_floor_ns={noise_floor_ns:.0}"
    ));
    report.extend(rows);
    report.finish();
}
