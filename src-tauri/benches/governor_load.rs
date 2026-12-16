//! Host-Load Governor build-lease, background QoS isolation, and SIGSTOP
//! pressure-relief benchmarks on the shared `benches/common` harness.
//!
//! Run with:
//!   cargo bench --manifest-path src-tauri/Cargo.toml --locked --bench governor_load -- --smoke
//!
//! Each worker is a bounded child process (this binary re-executed with
//! `WAYLODE_GOVERNOR_BENCH_WORKER=1`) capped at 16 MiB resident memory so
//! synthetic CI runs never exhaust host RAM. Synthetic CI pressure does not
//! replace a full host OOM soak on a memory-exhausted Mac.
//!
//! Rows:
//! * `ungoverned_4w_wave`: 4 parallel 16 MiB CPU+memory workers with no lease.
//! * `governed_2slot_4w_wave`: 4 workers bounded by 2 POSIX `fcntl` build slots
//!   (`sysload::lease::Dir`) and background OS priority.
//! * `ungoverned_8w_wave`: 8 parallel 16 MiB CPU+memory workers with no lease.
//! * `governed_2slot_8w_wave`: 8 workers bounded by 2 POSIX `fcntl` build slots
//!   and background OS priority.
//! * `sigstop_relief_4w`: time to stop 4 live worker processes with `SIGSTOP`
//!   and confirm stopped state via `waitpid(WUNTRACED)`.

mod common;

#[cfg(unix)]
mod bench_unix {
    use super::common::{interleave, percentile, Case, Report, Sample};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use waylode_lib::procguard::LockedSpawn;
    use waylode_lib::sysload::lease::{Dir, LeaseRecord, Own, Priority};

    const WORKER_ENV: &str = "WAYLODE_GOVERNOR_BENCH_WORKER";
    const LEASE_DIR_ENV: &str = "WAYLODE_GOVERNOR_BENCH_LEASE_DIR";
    const SLOTS_ENV: &str = "WAYLODE_GOVERNOR_BENCH_SLOTS";
    const MODE_ENV: &str = "WAYLODE_GOVERNOR_BENCH_MODE";
    const WORKER_MEM_MIB: usize = 16;
    const WORKER_CPU_MS: u64 = 90;

    fn apply_background_priority() {
        #[cfg(target_os = "macos")]
        unsafe {
            // PRIO_DARWIN_PROCESS = 4, PRIO_DARWIN_BG = 0x1000
            let _ = libc::setpriority(4, 0, 0x1000);
        }
        #[cfg(target_os = "linux")]
        unsafe {
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
    }

    fn make_lease_record(pid: i32) -> LeaseRecord {
        LeaseRecord {
            pid,
            start_us: 1,
            session_key: format!("bench-worker:{pid}"),
            priority: Priority::Run,
            terminal_session: None,
            run_id: Some(format!("bench-{pid}")),
            cwd: "/tmp".to_string(),
            label: "governor_load".to_string(),
            enqueued_mono_ns: 1,
            granted_mono_ns: None,
            tier_at_grant: None,
            verdict_unavailable_reason: None,
            overflow: false,
        }
    }

    /// Re-executed worker entry point. Returns `true` if this process ran as a
    /// worker and should exit immediately.
    pub fn maybe_run_worker() -> bool {
        if std::env::var_os(WORKER_ENV).is_none() {
            return false;
        }
        let mode = std::env::var(MODE_ENV).unwrap_or_else(|_| "work".to_string());
        let lease_dir = std::env::var_os(LEASE_DIR_ENV).map(PathBuf::from);
        let slots: usize = std::env::var(SLOTS_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let _grant = if let (Some(dir_path), true) = (lease_dir, slots > 0) {
            apply_background_priority();
            let dir = Dir::open(&dir_path).expect("open lease dir");
            let pid = std::process::id() as i32;
            let record = make_lease_record(pid);
            let ticket = dir.enqueue(&record).expect("enqueue lease ticket");
            let own = ticket.own();
            let grant = loop {
                let board = dir.board(&own);
                let held = board.occupied();
                if held < slots {
                    if let Some(slot) = Dir::free_slots(&board, &own).find(|&s| s <= slots) {
                        if let Ok(Some(g)) = dir.take(slot, &record) {
                            break g;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            };
            ticket.withdraw();
            Some(grant)
        } else {
            None
        };

        if mode == "sleep" {
            // Allocate 4 MiB and wait for SIGSTOP / SIGKILL.
            let mut buf = vec![0u8; 4 * 1024 * 1024];
            for page in buf.chunks_mut(4096) {
                page[0] = 1;
            }
            std::hint::black_box(&buf);
            // Signal readiness on stdout.
            use std::io::Write;
            let _ = std::io::stdout().write_all(b"R\n");
            let _ = std::io::stdout().flush();
            loop {
                std::thread::sleep(Duration::from_secs(30));
            }
        }

        // Bounded 16 MiB allocation with per-page touch + deterministic CPU work.
        let mut buf = vec![0u8; WORKER_MEM_MIB * 1024 * 1024];
        for (i, page) in buf.chunks_mut(4096).enumerate() {
            page[0] = (i & 0xff) as u8;
        }
        let deadline = Instant::now() + Duration::from_millis(WORKER_CPU_MS);
        let mut acc = 0u64;
        while Instant::now() < deadline {
            for chunk in buf.chunks(4096) {
                acc = acc.wrapping_add(chunk[0] as u64);
            }
        }
        std::hint::black_box(acc);
        true
    }

    #[cfg(target_os = "linux")]
    fn rss_kib(pid: u32) -> u64 {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
            return 0;
        };
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(num) = rest.split_whitespace().next() {
                    if let Ok(kib) = num.parse::<u64>() {
                        return kib;
                    }
                }
            }
        }
        0
    }

    #[cfg(target_os = "macos")]
    fn rss_kib(pid: u32) -> u64 {
        let Ok(out) = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output_locked()
        else {
            return 0;
        };
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    }

    fn run_worker_wave(workers: usize, slots: usize) -> Sample {
        let exe = std::env::current_exe().expect("current_exe");
        let temp = tempfile::tempdir().expect("tempdir");
        let lease_dir = temp.path().join("leases");
        if slots > 0 {
            let _ = Dir::open(&lease_dir).expect("init lease dir");
        }

        let started = Instant::now();
        let mut children: Vec<Child> = Vec::with_capacity(workers);
        for _ in 0..workers {
            let mut cmd = Command::new(&exe);
            cmd.env(WORKER_ENV, "1")
                .env(MODE_ENV, "work")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if slots > 0 {
                cmd.env(LEASE_DIR_ENV, &lease_dir)
                    .env(SLOTS_ENV, slots.to_string());
            }
            children.push(cmd.spawn_locked().expect("spawn worker"));
        }

        let mut probe_overshoot_ns: Vec<u64> = Vec::with_capacity(256);
        let mut peak_rss_kib = 0u64;

        loop {
            let mut alive = false;
            let mut sum_rss = 0u64;
            for child in &mut children {
                if child.try_wait().expect("try_wait").is_none() {
                    alive = true;
                    sum_rss = sum_rss.saturating_add(rss_kib(child.id()));
                }
            }
            if sum_rss > peak_rss_kib {
                peak_rss_kib = sum_rss;
            }
            if !alive {
                break;
            }
            // Foreground scheduling-latency probe: 1 ms sleep overshoot.
            let t0 = Instant::now();
            std::thread::sleep(Duration::from_millis(1));
            let dt = t0.elapsed();
            let overshoot = dt.saturating_sub(Duration::from_millis(1));
            probe_overshoot_ns.push(overshoot.as_nanos().min(u64::MAX as u128) as u64);
        }

        let elapsed = started.elapsed();
        for mut child in children {
            let status = child.wait().expect("wait worker");
            assert!(status.success(), "worker exited with {status}");
        }

        probe_overshoot_ns.sort_unstable();
        let fg_p95_us = if probe_overshoot_ns.is_empty() {
            0.0
        } else {
            percentile(&probe_overshoot_ns, 0.95) as f64 / 1_000.0
        };
        let peak_rss_mib = peak_rss_kib as f64 / 1024.0;

        Sample::default()
            .elapsed(elapsed)
            .counter("workers", workers as u64)
            .counter("slots", slots as u64)
            .counter("worker_mem_mib", WORKER_MEM_MIB as u64)
            .metric("fg_probe_p95_us", fg_p95_us)
            .metric("peak_worker_rss_mib", peak_rss_mib)
    }

    fn run_sigstop_relief_case(workers: usize) -> Sample {
        use std::io::Read;
        let exe = std::env::current_exe().expect("current_exe");
        let mut children: Vec<Child> = Vec::with_capacity(workers);
        for _ in 0..workers {
            let mut child = Command::new(&exe)
                .env(WORKER_ENV, "1")
                .env(MODE_ENV, "sleep")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn_locked()
                .expect("spawn sleep worker");
            let mut ready = [0u8; 2];
            child
                .stdout
                .as_mut()
                .expect("piped stdout")
                .read_exact(&mut ready)
                .expect("worker ready");
            children.push(child);
        }

        let pids: Vec<libc::pid_t> = children.iter().map(|c| c.id() as libc::pid_t).collect();

        let started = Instant::now();
        for &pid in &pids {
            let rc = unsafe { libc::kill(pid, libc::SIGSTOP) };
            assert_eq!(rc, 0, "SIGSTOP failed for pid {pid}");
        }
        for &pid in &pids {
            let mut status: libc::c_int = 0;
            let waited = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
            assert_eq!(waited, pid, "waitpid(WUNTRACED) failed for pid {pid}");
            assert!(libc::WIFSTOPPED(status), "expected pid {pid} to be stopped");
        }
        let elapsed = started.elapsed();

        // Resume and reap cleanly outside timed span.
        for &pid in &pids {
            unsafe {
                let _ = libc::kill(pid, libc::SIGCONT);
                let _ = libc::kill(pid, libc::SIGKILL);
            }
        }
        for mut child in children {
            let _ = child.wait();
        }

        Sample::default()
            .elapsed(elapsed)
            .counter("workers", workers as u64)
            .metric("sigstop_us", elapsed.as_nanos() as f64 / 1_000.0)
    }

    pub fn run_bench() {
        let mut report = Report::new("governor_load");
        report.note(
            "bounded 16 MiB/worker synthetic wave (POSIX fcntl build leases + background QoS + SIGSTOP relief); synthetic CI pressure != full host OOM soak",
        );

        let rounds = report.opts.samples(5);
        let warmup = report.opts.warmup(1);

        let cases = vec![
            Case::new("ungoverned_4w_wave", || run_worker_wave(4, 0)).ungated(),
            Case::new("governed_2slot_4w_wave", || run_worker_wave(4, 2)).ungated(),
            Case::new("ungoverned_8w_wave", || run_worker_wave(8, 0)).ungated(),
            Case::new("governed_2slot_8w_wave", || run_worker_wave(8, 2)).ungated(),
            Case::new("sigstop_relief_4w", || run_sigstop_relief_case(4)).ungated(),
        ];

        let rows = interleave(cases, rounds, warmup);
        report.extend(rows);
        report.finish();
    }

    #[allow(dead_code)]
    fn _assert_own_type(_: &Path) -> Own {
        Own::default()
    }
}

fn main() {
    #[cfg(unix)]
    {
        if bench_unix::maybe_run_worker() {
            return;
        }
        bench_unix::run_bench();
    }
    #[cfg(not(unix))]
    {
        let mut report = common::Report::new("governor_load");
        report.note("governor_load requires Unix POSIX fcntl leases and SIGSTOP");
        report.finish();
    }
}
