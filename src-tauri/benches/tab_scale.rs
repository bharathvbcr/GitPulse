//! Timed 1,000-tab scaling benchmark against the real native watch pool.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench tab_scale`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the report).
//!
//! Exercises 24, 100, 500, and 1,000 open repository tabs backed by real Git
//! repositories on disk, driving the real native `WatcherState` through
//! `watcher::bench_seam::start_idle_watch` and `watcher::unwatch` with an LRU
//! watch pool capped at `WATCH_POOL_SIZE = 24` (matching
//! `src/lib/repos/watchPool.ts`). Nothing in the native watch pool is mocked.
//!
//! Reports per scale (24, 100, 500, 1,000 tabs):
//! * `hydrate <N> tabs`: workspace hydration time, active OS watcher count
//!   (`<= 24`), and resident memory (`rss_mib`).
//! * `tab_switch <N> tabs`: latency (`min`, `p50`, `p95`) to activate a parked
//!   tab (LRU eviction + real native watch registration + git HEAD/status read),
//!   active OS watcher count (`<= 24`), and `rss_mib`.

mod common;

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::watcher::bench_seam::start_idle_watch;
use waylode_lib::watcher::{unwatch, unwatch_all, WatcherState};

/// Matches `WATCH_POOL_SIZE` in `src/lib/repos/watchPool.ts:L31`.
const WATCH_POOL_SIZE: usize = 24;
const TAB_SCALES: [usize; 4] = [24, 100, 500, 1_000];
const MAX_TABS: usize = 1_000;

/// Pure LRU watch pool matching `createWatchPool(WATCH_POOL_SIZE)`.
struct WatchPool {
    capacity: usize,
    held: VecDeque<String>,
}

impl WatchPool {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            held: VecDeque::with_capacity(capacity),
        }
    }

    fn admit(&mut self, key: &str, foreground: bool) -> (bool, Option<String>) {
        if let Some(pos) = self.held.iter().position(|k| k == key) {
            let existing = self.held.remove(pos).expect("pos in bounds");
            self.held.push_back(existing);
            return (true, None);
        }
        let mut evicted = None;
        if self.held.len() >= self.capacity {
            if !foreground {
                return (false, None);
            }
            evicted = self.held.pop_front();
        }
        self.held.push_back(key.to_string());
        (true, evicted)
    }

    fn clear(&mut self) {
        self.held.clear();
    }
}

/// Current process resident set size in MiB.
fn current_rss_mib() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let rss_pages: u64 = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            // SAFETY: sysconf(_SC_PAGESIZE) is a standard read-only POSIX query.
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
            return (rss_pages * page_size) as f64 / (1024.0 * 1024.0);
        }
        0.0
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: getrusage writes into a zeroed rusage struct; on macOS ru_maxrss is in bytes.
        let usage = unsafe {
            let mut u: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut u);
            u
        };
        usage.ru_maxrss as f64 / (1024.0 * 1024.0)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0.0
    }
}

/// Build `MAX_TABS` minimal real Git repositories hermetically by initializing
/// one template repo and cloning it on disk.
fn build_repo_fixtures(root: &Path, count: usize) -> Vec<String> {
    let template = root.join("template");
    std::fs::create_dir_all(&template).expect("create template dir");
    git(&template, &["init", "-q", "-b", "main"]);
    git(&template, &["config", "user.name", "Bench"]);
    git(&template, &["config", "user.email", "bench@example.com"]);
    std::fs::write(template.join("README.md"), "# Fixture repo\n").expect("write readme");
    git(&template, &["add", "README.md"]);
    git(&template, &["commit", "-q", "-m", "chore: initial commit"]);

    let repos_dir = root.join("repos");
    std::fs::create_dir_all(&repos_dir).expect("create repos dir");
    let mut paths = Vec::with_capacity(count);

    #[cfg(target_os = "macos")]
    let cp_args = ["-cRp"];
    #[cfg(not(target_os = "macos"))]
    let cp_args = ["-a", "--reflink=auto"];

    for i in 0..count {
        let dest = repos_dir.join(format!("repo-{i:04}"));
        let status = std::process::Command::new("cp")
            .args(cp_args)
            .arg(&template)
            .arg(&dest)
            .status_locked()
            .expect("spawn cp");
        assert!(status.success(), "cp template -> {} failed", dest.display());
        trust_repo(&dest);
        paths.push(dest.to_str().expect("utf-8").to_string());
    }
    paths
}

fn hydrate_tabs(state: &WatcherState, pool: &mut WatchPool, repos: &[String]) -> (Duration, usize) {
    let started = Instant::now();
    // Simulate workspace hydration: register all N open tab entries, admitting
    // the most-recent WATCH_POOL_SIZE into live OS watchers and parking the rest.
    let mut tab_states: Vec<(&str, bool)> = Vec::with_capacity(repos.len());
    for (idx, path) in repos.iter().enumerate() {
        let foreground = idx == 0;
        let (admitted, evicted) = pool.admit(path, foreground);
        if let Some(old) = evicted {
            unwatch(state, old).expect("unwatch evicted");
        }
        if admitted {
            start_idle_watch(state, path).expect("start_idle_watch");
        }
        tab_states.push((path.as_str(), admitted));
    }
    std::hint::black_box(&tab_states);
    let elapsed = started.elapsed();
    let active = state.diagnostics().len();
    assert!(
        active <= WATCH_POOL_SIZE,
        "active OS watchers {active} exceeded WATCH_POOL_SIZE {WATCH_POOL_SIZE}"
    );
    (elapsed, active)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("tab_scale");
    let temp = tempfile::tempdir().expect("temp dir");

    let build_started = Instant::now();
    let all_repos = build_repo_fixtures(temp.path(), MAX_TABS);
    let build_elapsed = build_started.elapsed();

    let hydrate_rounds = report.opts.samples(3);
    let switch_rounds = report.opts.samples(15);
    let switch_warmup = report.opts.warmup(2);

    let mut all_rows = Vec::new();

    for &scale in &TAB_SCALES {
        let slice = &all_repos[..scale];

        // 1. Measure workspace hydration at this tab count.
        let hydrate_case = Case::new(format!("hydrate {scale} tabs"), || {
            let state = WatcherState::default();
            let mut pool = WatchPool::new(WATCH_POOL_SIZE);
            let (elapsed, active) = hydrate_tabs(&state, &mut pool, slice);
            let rss_mib = current_rss_mib();
            unwatch_all(&state).expect("unwatch_all");
            pool.clear();
            Sample::default()
                .counter("open_tabs", scale as u64)
                .counter("active_watchers", active as u64)
                .metric("rss_mib", rss_mib)
                .elapsed(elapsed)
        });
        let hydrate_rows = interleave(vec![hydrate_case], hydrate_rounds, report.opts.warmup(1));
        all_rows.extend(hydrate_rows);

        // 2. Measure tab-switch latency (activating a parked tab when scale > 24,
        //    or rotating tabs when scale == 24) with real OS watcher eviction +
        //    registration + git HEAD read.
        let state = WatcherState::default();
        let mut pool = WatchPool::new(WATCH_POOL_SIZE);
        let (_, active_after_hydrate) = hydrate_tabs(&state, &mut pool, slice);
        assert_eq!(active_after_hydrate, scale.min(WATCH_POOL_SIZE));

        let mut cursor = WATCH_POOL_SIZE % scale;
        let switch_case = Case::new(format!("tab_switch {scale} tabs"), || {
            let target = &slice[cursor % scale];
            cursor = (cursor + 1) % scale;

            let started = Instant::now();
            let (admitted, evicted) = pool.admit(target, true);
            if let Some(old) = evicted {
                unwatch(&state, old).expect("unwatch evicted during tab switch");
            }
            if admitted {
                start_idle_watch(&state, target).expect("start_idle_watch during tab switch");
            }
            let head = GitReader::head_id(target).expect("head_id during tab switch");
            let elapsed = started.elapsed();
            std::hint::black_box(&head);

            let active = state.diagnostics().len();
            assert!(
                active <= WATCH_POOL_SIZE,
                "active OS watchers {active} exceeded WATCH_POOL_SIZE {WATCH_POOL_SIZE}"
            );
            let rss_mib = current_rss_mib();
            Sample::default()
                .counter("open_tabs", scale as u64)
                .counter("active_watchers", active as u64)
                .metric("rss_mib", rss_mib)
                .elapsed(elapsed)
        });
        let switch_rows = interleave(vec![switch_case], switch_rounds, switch_warmup);
        all_rows.extend(switch_rows);

        unwatch_all(&state).expect("cleanup watchers");
    }

    report.note(format!(
        "{MAX_TABS} real minimal Git repositories built hermetically in {build_elapsed:.1?}; \
         LRU watch pool capped at WATCH_POOL_SIZE={WATCH_POOL_SIZE} driving real native WatcherState"
    ));
    report.extend(all_rows);
    report.finish();
}
