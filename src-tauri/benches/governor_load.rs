//! Interleaved governed-vs-ungoverned synthetic build load benchmark.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench governor_load`
//! (or `-- --smoke` for 3 bounded rounds).
//!
//! Measures whether Waylode's build-slot leases (`sysload::lease`), background
//! QoS isolation (`procguard::spawn_background` / `PRIO_DARWIN_BG` on macOS,
//! `setpriority(PRIO_PROCESS, 0, 19)` on Linux), and `SIGSTOP` pressure relief
//! (`procguard::signal::signal_process`) protect foreground responsiveness and
//! bound concurrent memory footprint under 4-worker and 8-worker synthetic CPU
//! and memory workloads.
//!
//! # Safety & hermeticity
//!
//! * Hermetic `HOME` via `mod common;` and a dedicated temp directory for
//!   `sysload::lease::Dir` — never reads or mutates the developer's live lease
//!   directory or trust store.
//! * Strict memory ceiling: each synthetic worker allocates `WORKER_MEM_MIB`
//!   (16 MiB), so even 8 ungoverned workers peak at <= 128 MiB total RSS and
//!   cannot trigger OOM kills on shared GitHub Actions runners.
//! * Synthetic CI pressure does **not** replace a full host OOM soak on a
//!   memory-exhausted machine; that scope boundary is recorded in the report
//!   notes and docs.

mod common;

#[cfg(unix)]
mod unix_bench {
    use std::io::{BufRead, BufReader};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::common::{interleave, measure, percentile, Case, Report, Sample};
    use waylode_lib::procguard::{LockedSpawn, Ownership, Registration};
    use waylode_lib::sysload::lease::{
        capacity, may_take, order, Dir as LeaseDir, LeaseRecord, Load, Own, Priority, DEFAULT_SLOTS,
    };
    use waylode_lib::sysload::{OsSensor, PublishedVerdict, Sensor, Tier};

    const FULL_ROUNDS: usize = 5;
    const FULL_WARMUP: usize = 1;

    /// Per-worker synthetic memory ceiling (16 MiB -> 8 workers <= 128 MiB).
    const WORKER_MEM_MIB: usize = 16;
    /// Synthetic CPU mixing passes per worker (~50-90 ms on a 4-core runner).
    const WORKER_CPU_PASSES: usize = 6;
    /// Number of workers used in the `SIGSTOP` pressure-relief recovery row.
    const RELIEF_WORKERS: usize = 4;

    const ARG_WORKER: &str = "--bench-gov-worker";
    const ARG_MODE: &str = "--gov-mode";
    const ARG_LEASE_DIR: &str = "--gov-lease-dir";
    const ARG_CONFIGURED_SLOTS: &str = "--gov-slots";
    const ARG_BG_QOS: &str = "--gov-bg";
    const ARG_WORKER_ID: &str = "--gov-id";

    /// RAII guard that ensures no spawned worker is ever left stopped or running
    /// on panic or early return.
    struct ChildGuard {
        children: Vec<Child>,
        registrations: Vec<Registration>,
    }

    impl ChildGuard {
        fn new() -> Self {
            Self {
                children: Vec::new(),
                registrations: Vec::new(),
            }
        }

        fn push(&mut self, child: Child, reg: Option<Registration>) {
            self.children.push(child);
            if let Some(r) = reg {
                self.registrations.push(r);
            }
        }

        fn terminate_all(&mut self) {
            for mut child in self.children.drain(..) {
                let pid = child.id() as i32;
                // Always SIGCONT before SIGKILL so a stopped child dies immediately.
                unsafe {
                    libc::kill(pid, libc::SIGCONT);
                    libc::kill(pid, libc::SIGKILL);
                }
                let _ = child.wait();
            }
            self.registrations.clear();
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            self.terminate_all();
        }
    }

    fn elevated_verdict() -> PublishedVerdict {
        PublishedVerdict {
            tier: Tier::Elevated,
            binding: None,
            admit: true,
            shed_background: true,
            shed_reactive: false,
        }
    }

    /// Runs inside the re-exec'd child worker process.
    pub fn maybe_run_worker() -> bool {
        let mut is_worker = false;
        let mut mode = "load".to_string();
        let mut lease_root: Option<String> = None;
        let mut configured: u32 = DEFAULT_SLOTS;
        let mut bg = false;
        let mut worker_id = "0".to_string();

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                ARG_WORKER => is_worker = true,
                ARG_MODE => {
                    if let Some(v) = args.next() {
                        mode = v;
                    }
                }
                ARG_LEASE_DIR => lease_root = args.next(),
                ARG_CONFIGURED_SLOTS => {
                    if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                        configured = v;
                    }
                }
                ARG_BG_QOS => bg = true,
                ARG_WORKER_ID => {
                    if let Some(v) = args.next() {
                        worker_id = v;
                    }
                }
                _ => {}
            }
        }
        if !is_worker {
            return false;
        }
        if bg {
            // On macOS, `procguard::spawn_background` already applied PRIO_DARWIN_BG.
            // On Linux, lower scheduling priority via nice(19).
            #[cfg(target_os = "linux")]
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            }
        }

        // Acquire a real POSIX fcntl build-slot lease when governed.
        let _grant = lease_root
            .as_deref()
            .map(|root| acquire_lease(Path::new(root), configured, &worker_id));

        let bytes = WORKER_MEM_MIB * 1024 * 1024;
        let mut buf = vec![0u8; bytes];
        // Touch every 4 KiB page so RSS is actually committed.
        for (idx, chunk) in buf.chunks_mut(4096).enumerate() {
            chunk[0] = (idx & 0xff) as u8;
        }

        if mode == "relief" {
            // Signal parent that memory is resident and CPU churn is starting.
            println!("READY");
            use std::io::Write;
            let _ = std::io::stdout().flush();
            let mut acc: u64 = 0x9e37_79b9_7f4a_7c15;
            loop {
                for chunk in buf.chunks_mut(4096) {
                    acc = acc.wrapping_mul(6364136223846793005).wrapping_add(1);
                    chunk[0] ^= (acc & 0xff) as u8;
                }
                std::hint::black_box(acc);
            }
        } else {
            let mut acc: u64 = 0x517c_c1b7_2722_0a95;
            for pass in 0..WORKER_CPU_PASSES {
                for chunk in buf.chunks_mut(4096) {
                    for _ in 0..64 {
                        acc = acc
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(pass as u64 + 1);
                    }
                    chunk[0] ^= (acc & 0xff) as u8;
                }
            }
            std::hint::black_box((acc, buf[0]));
        }
        true
    }

    fn acquire_lease(
        lease_root: &Path,
        configured: u32,
        worker_id: &str,
    ) -> waylode_lib::sysload::lease::Grant {
        let dir = LeaseDir::open(lease_root).expect("open hermetic lease dir");
        let pid = std::process::id() as i32;
        let start_us = waylode_lib::sysload::process_start_us(std::process::id()).unwrap_or(0);
        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut record = LeaseRecord {
            pid,
            start_us,
            session_key: format!("bench:worker-{worker_id}"),
            priority: Priority::Run,
            terminal_session: None,
            run_id: Some(format!("bench-{worker_id}")),
            cwd: lease_root.to_string_lossy().into_owned(),
            label: "bench-worker".to_string(),
            enqueued_mono_ns: now_ns,
            granted_mono_ns: None,
            tier_at_grant: Some(Tier::Elevated),
            verdict_unavailable_reason: None,
            overflow: false,
        };
        let ticket = dir.enqueue(&record).expect("enqueue lease ticket");
        let own = ticket.own();
        let cap = capacity(configured, &Load::Verdict(elevated_verdict()));

        loop {
            let mut board = dir.board(&own);
            order(&mut board.waiters, &board.holders);
            let rank = board
                .waiters
                .iter()
                .position(|w| w.record.pid == pid)
                .unwrap_or(0);
            if may_take(rank, board.occupied(), &cap) {
                for slot in LeaseDir::free_slots(&board, &own) {
                    record.granted_mono_ns = Some(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_nanos() as u64),
                    );
                    if let Ok(Some(grant)) = dir.take(slot, &record) {
                        ticket.withdraw();
                        return grant;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_pid_rss_bytes(pid: u32) -> u64 {
        #[cfg(target_os = "linux")]
        {
            if let Ok(statm) = std::fs::read_to_string(format!("/proc/{pid}/statm")) {
                let resident_pages = statm
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
                return resident_pages.saturating_mul(page_size);
            }
            0
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            0
        }
    }

    fn is_pid_stopped(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                if let Some(rparen) = stat.rfind(')') {
                    let state = stat[rparen + 1..].trim_start().chars().next();
                    return matches!(state, Some('T' | 't'));
                }
            }
            false
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut status: libc::c_int = 0;
            let rc = unsafe {
                libc::waitpid(
                    pid as libc::pid_t,
                    &mut status,
                    libc::WNOHANG | libc::WUNTRACED,
                )
            };
            rc == pid as libc::pid_t && libc::WIFSTOPPED(status)
        }
    }

    /// Runs a foreground responsiveness probe on a dedicated thread until `stop`
    /// is set, returning sorted per-tick latencies in microseconds.
    fn spawn_fg_probe(stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<u64>> {
        std::thread::spawn(move || {
            let interval = Duration::from_millis(2);
            let mut samples_us = Vec::with_capacity(256);
            while !stop.load(Ordering::Acquire) {
                let target_start = Instant::now();
                std::thread::sleep(interval);
                // Small deterministic foreground UI-like work unit.
                let mut acc = 1u64;
                for i in 1..=2_000u64 {
                    acc = acc.wrapping_mul(2862933555777941757).wrapping_add(i);
                }
                std::hint::black_box(acc);
                let elapsed = target_start.elapsed();
                let overshoot_us = elapsed.saturating_sub(interval).as_micros() as u64;
                samples_us.push(overshoot_us);
            }
            if samples_us.is_empty() {
                samples_us.push(0);
            }
            samples_us.sort_unstable();
            samples_us
        })
    }

    fn read_swap_bytes(sensor: &mut OsSensor) -> u64 {
        sensor.sample().swap_used.value().unwrap_or(0)
    }

    fn spawn_worker(
        exe: &Path,
        mode: &str,
        worker_id: usize,
        governed: bool,
        lease_dir: Option<&Path>,
        pipe_stdout: bool,
    ) -> (Child, Option<Registration>) {
        let mut cmd = Command::new(exe);
        cmd.arg(ARG_WORKER)
            .arg(ARG_MODE)
            .arg(mode)
            .arg(ARG_WORKER_ID)
            .arg(worker_id.to_string())
            .arg(ARG_CONFIGURED_SLOTS)
            .arg(DEFAULT_SLOTS.to_string())
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if pipe_stdout {
            cmd.stdout(Stdio::piped());
        } else {
            cmd.stdout(Stdio::null());
        }
        if governed {
            cmd.arg(ARG_BG_QOS);
            if let Some(dir) = lease_dir {
                cmd.arg(ARG_LEASE_DIR).arg(dir);
            }
            let (child, reg) = waylode_lib::procguard::spawn_background(
                &mut cmd,
                "bench-governed-worker",
                Ownership::Owned,
            )
            .expect("spawn governed worker");
            (child, Some(reg))
        } else {
            (cmd.spawn_locked().expect("spawn ungoverned worker"), None)
        }
    }

    fn run_worker_wave(exe: &Path, workers: usize, governed: bool) -> Sample {
        let lease_tmp = tempfile::tempdir().expect("temp lease dir");
        let lease_path = lease_tmp.path().join("leases");
        let sensor_tmp = tempfile::tempdir().expect("temp sensor dir");
        let mut sensor = OsSensor::new(sensor_tmp.path());
        let swap_start = read_swap_bytes(&mut sensor);

        let lease_dir = if governed {
            Some(LeaseDir::open(&lease_path).expect("open lease dir"))
        } else {
            None
        };
        let cap = if governed {
            capacity(DEFAULT_SLOTS, &Load::Verdict(elevated_verdict())).slots as u64
        } else {
            0
        };

        let stop_probe = Arc::new(AtomicBool::new(false));
        let probe_handle = spawn_fg_probe(Arc::clone(&stop_probe));

        let started = Instant::now();
        let mut guard = ChildGuard::new();
        let mut pids = Vec::with_capacity(workers);
        for id in 0..workers {
            let (child, reg) = spawn_worker(
                exe,
                "load",
                id,
                governed,
                governed.then_some(lease_path.as_path()),
                false,
            );
            pids.push(child.id());
            guard.push(child, reg);
        }

        // Sample active slot occupancy, aggregate worker RSS, and swap delta while
        // the wave is in flight.
        let mut peak_rss_bytes = 0u64;
        let mut peak_swap_delta_bytes = 0u64;
        let mut peak_active_slots = 0usize;
        let mut remaining = workers;
        let mut finished = vec![false; workers];
        let mut completed_workers = 0u64;

        while remaining > 0 {
            let mut rss_sum = 0u64;
            for (idx, child) in guard.children.iter_mut().enumerate() {
                if finished[idx] {
                    continue;
                }
                rss_sum = rss_sum.saturating_add(read_pid_rss_bytes(pids[idx]));
                if let Ok(Some(status)) = child.try_wait() {
                    finished[idx] = true;
                    remaining -= 1;
                    if status.success() {
                        completed_workers += 1;
                    }
                }
            }
            peak_rss_bytes = peak_rss_bytes.max(rss_sum);
            let swap_now = read_swap_bytes(&mut sensor);
            peak_swap_delta_bytes = peak_swap_delta_bytes.max(swap_now.saturating_sub(swap_start));
            if let Some(ref dir) = lease_dir {
                let occupied = dir.board(&Own::default()).occupied();
                peak_active_slots = peak_active_slots.max(occupied);
            } else {
                peak_active_slots = peak_active_slots.max(remaining);
            }
            if remaining > 0 {
                std::thread::sleep(Duration::from_millis(4));
            }
        }

        let elapsed = started.elapsed();
        // Every child was already reaped via `try_wait()` once `remaining == 0`.
        guard.children.clear();
        guard.registrations.clear();
        assert_eq!(
            completed_workers, workers as u64,
            "all {workers} synthetic workers must exit 0 (governed={governed})"
        );

        stop_probe.store(true, Ordering::Release);
        let probe_us = probe_handle.join().expect("join foreground probe");
        let fg_p50_us = percentile(&probe_us, 0.50) as f64;
        let fg_p95_us = percentile(&probe_us, 0.95) as f64;
        let fg_max_us = *probe_us.last().unwrap_or(&0) as f64;

        Sample::default()
            .elapsed(elapsed)
            .counter("completed_workers", completed_workers)
            .counter("lease_slots_cap", cap)
            .metric("fg_probe_p50_us", fg_p50_us)
            .metric("fg_probe_p95_us", fg_p95_us)
            .metric("fg_probe_max_us", fg_max_us)
            .metric(
                "peak_footprint_mib",
                peak_rss_bytes as f64 / (1024.0 * 1024.0),
            )
            .metric(
                "peak_swap_delta_mib",
                peak_swap_delta_bytes as f64 / (1024.0 * 1024.0),
            )
            .metric("active_slots_peak", peak_active_slots as f64)
    }

    /// Measures `SIGSTOP` time-to-relief through `procguard::signal::signal_process`
    /// and confirms foreground probe latency drops once the synthetic workers are frozen.
    fn run_sigstop_relief(exe: &Path) -> Sample {
        let sensor_tmp = tempfile::tempdir().expect("temp sensor dir");
        let mut sensor = OsSensor::new(sensor_tmp.path());
        let swap_start = read_swap_bytes(&mut sensor);

        let mut guard = ChildGuard::new();
        let mut pids = Vec::with_capacity(RELIEF_WORKERS);
        let mut start_times = Vec::with_capacity(RELIEF_WORKERS);

        for id in 0..RELIEF_WORKERS {
            let (mut child, reg) = spawn_worker(exe, "relief", id, false, None, true);
            let stdout = child.stdout.take().expect("relief worker stdout");
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            assert_eq!(line.trim(), "READY", "relief worker failed to signal READY");
            let pid = child.id();
            let start_us = waylode_lib::sysload::process_start_us(pid).unwrap_or(0);
            pids.push(pid);
            start_times.push(start_us);
            guard.push(child, reg);
        }

        let peak_rss_bytes: u64 = pids.iter().map(|&pid| read_pid_rss_bytes(pid)).sum();
        let swap_before = read_swap_bytes(&mut sensor);

        // Measure foreground probe while workers are actively churning CPU + memory.
        let stop_before = Arc::new(AtomicBool::new(false));
        let probe_before = spawn_fg_probe(Arc::clone(&stop_before));
        std::thread::sleep(Duration::from_millis(60));
        stop_before.store(true, Ordering::Release);
        let before_us = probe_before.join().expect("join before probe");
        let fg_p95_before_us = percentile(&before_us, 0.95) as f64;

        // Deliver SIGSTOP through the same procguard signal seam `sysload::relief` uses.
        let relief_start = Instant::now();
        let start_of = |p: i32| {
            u32::try_from(p)
                .ok()
                .and_then(waylode_lib::sysload::process_start_us)
        };
        for (&pid, &start_us) in pids.iter().zip(&start_times) {
            waylode_lib::procguard::signal::signal_process(
                pid as i32,
                start_us,
                &start_of,
                libc::SIGSTOP,
                "bench-relief-stop",
            )
            .expect("deliver SIGSTOP");
        }

        // Wait until all workers are confirmed stopped by the OS.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stopped_verified;
        loop {
            stopped_verified = pids.iter().filter(|&&pid| is_pid_stopped(pid)).count() as u64;
            if stopped_verified == RELIEF_WORKERS as u64 || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_micros(250));
        }
        let time_to_relief = relief_start.elapsed();
        assert_eq!(
            stopped_verified, RELIEF_WORKERS as u64,
            "all {RELIEF_WORKERS} workers should enter stopped state after SIGSTOP"
        );

        // Measure foreground probe while workers are frozen.
        let stop_after = Arc::new(AtomicBool::new(false));
        let probe_after = spawn_fg_probe(Arc::clone(&stop_after));
        std::thread::sleep(Duration::from_millis(60));
        stop_after.store(true, Ordering::Release);
        let after_us = probe_after.join().expect("join after probe");
        let fg_p95_after_us = percentile(&after_us, 0.95) as f64;

        let swap_after = read_swap_bytes(&mut sensor);
        let peak_swap_delta = swap_before.max(swap_after).saturating_sub(swap_start);

        // Clean resume + terminate.
        guard.terminate_all();

        Sample::default()
            .elapsed(time_to_relief)
            .counter("relief_stops_verified", stopped_verified)
            .metric("time_to_relief_ms", time_to_relief.as_secs_f64() * 1000.0)
            .metric("fg_probe_p95_before_us", fg_p95_before_us)
            .metric("fg_probe_p95_after_us", fg_p95_after_us)
            .metric(
                "peak_footprint_mib",
                peak_rss_bytes as f64 / (1024.0 * 1024.0),
            )
            .metric(
                "peak_swap_delta_mib",
                peak_swap_delta as f64 / (1024.0 * 1024.0),
            )
    }

    pub fn run() {
        if maybe_run_worker() {
            return;
        }
        let exe: PathBuf = std::env::current_exe().expect("current_exe");
        let mut report = Report::new("governor_load");
        let rounds = report.opts.samples(FULL_ROUNDS);
        let warmup = report.opts.warmup(FULL_WARMUP);
        let elevated_slots = capacity(DEFAULT_SLOTS, &Load::Verdict(elevated_verdict())).slots;

        report.note(format!(
            "synthetic CPU+memory workers ({WORKER_MEM_MIB} MiB cap/worker, <= {} MiB at 8 workers); governed = build-slot lease ({elevated_slots} slots at Elevated tier) + background QoS; synthetic CI pressure does not replace a full host OOM soak",
            WORKER_MEM_MIB * 8
        ));

        let exe_4u = exe.clone();
        let exe_4g = exe.clone();
        let exe_8u = exe.clone();
        let exe_8g = exe.clone();

        let rows = interleave(
            vec![
                Case::new("workers 4: ungoverned", move || {
                    run_worker_wave(&exe_4u, 4, false)
                })
                .ungated(),
                Case::new("workers 4: governed (lease+qos)", move || {
                    run_worker_wave(&exe_4g, 4, true)
                })
                .ungated(),
                Case::new("workers 8: ungoverned", move || {
                    run_worker_wave(&exe_8u, 8, false)
                })
                .ungated(),
                Case::new("workers 8: governed (lease+qos)", move || {
                    run_worker_wave(&exe_8g, 8, true)
                })
                .ungated(),
            ],
            rounds,
            warmup,
        );
        report.extend(rows);

        let relief_row = measure(
            Case::new("pressure_relief: sigstop_recovery", move || {
                run_sigstop_relief(&exe)
            })
            .ungated(),
            rounds,
            warmup,
        );
        report.push(relief_row);

        report.finish();
    }
}

#[cfg(unix)]
fn main() {
    unix_bench::run();
}

#[cfg(not(unix))]
fn main() {
    println!("governor_load requires Unix POSIX record locks and SIGSTOP; nothing to measure");
}
