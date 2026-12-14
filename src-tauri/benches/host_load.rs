//! What one host-load sampler tick costs, on this machine's real process
//! table.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench host_load`
//! (add `-- --smoke` for CI smoke mode, `-- --json <path>` or
//! `GITPULSE_BENCH_JSON_DIR` for machine-readable reports). Uses the shared
//! harness in `benches/common/mod.rs` so `scripts/bench-compare.mjs` can track
//! regressions across builds on the same runner class.
//!
//! Results are **real**: no fixture processes are started — the card caps a
//! fixture wave at 16 processes, so a ~1,000-process table is measured where
//! it already exists, and each row reports how many processes it actually read
//! via `.metric("processes", ...)`. A machine with fewer reports fewer rather
//! than assuming a fixed count.
//!
//! Rows:
//! * `scan (cold)`: a fresh scanner, so every process's identity
//!   (`KERN_PROCARGS2` / `/proc`) is read. The sampler still pays this.
//!   `observe_sessions` does not; its cost is the fresh-process table below.
//! * `scan (warm)`: the sampler's steady state — identities cached by pid and
//!   start time, so only footprints, disk writes and CPU are read per process.
//! * `host probe`: the host-wide sysctls / `/proc` reads, `host_statistics64`,
//!   load, disk, thermal and power.
//! * `publish + read`: one snapshot write under the sequence lock and one
//!   reader decode, in a temp directory (deterministic `ops=1` counter,
//!   time-gated).
//!
//! `GITPULSE_HOST_LOAD_ONCE=scan|sessions|mcp_sessions|collision` runs one sample
//! in this process and exits. `waylode-hook` and `waylode_sessions` inspect
//! a cold process scan, so those are the figures for CLI/MCP one-shot callers;
//! the rows above reuse one process.
//!
//! Fresh release processes, 15 each, on 2026-10-14. Before is the full table
//! read `observe_sessions` used to pay (1,247–1,250 processes, 33 sessions).
//! After is `observe_sessions` once it reads arguments only for processes
//! that could be agents (1,197–1,205 processes, 35 sessions). Min is the
//! number to compare.
//!
//! | | min | p50 | p95 | worst |
//! |---|---|---|---|---|
//! | before, full scan | 20.34 ms | 22.95 ms | 29.61 ms | 29.82 ms |
//! | after, `observe_sessions` | 3.76 ms | 5.84 ms | 14.02 ms | 15.12 ms |
//! | after, full scan (sampler, unchanged path) | 17.70 ms | 21.42 ms | 33.82 ms | 34.85 ms |
//!
//! The collision-risk call around that scan is dominated by git worktree
//! listing. Before: min 377.5 ms, p50 646.0 ms, p95 969.0 ms, worst 1005.2 ms
//! (12 worktrees). After: min 287.1 ms, p50 340.6 ms, p95 563.7 ms, worst
//! 1049.4 ms (11 worktrees). `sessions_ok` was true throughout.
//!
//! Fresh release processes, 15 each, on 2026-11-14 (S3-04 `ft-9cfa527403d342da25e756db971761c5`,
//! tied to `ft-7ba9b4b2`'s `observe_sessions` baseline on this host under ~27 live
//! sessions; `mcp_sessions` adds Claude registry, CARD 11 attribution, ledger bindings,
//! and hub snapshot read with zero `git` spawns):
//!
//! | | min | p50 | p95 | worst |
//! |---|---|---|---|---|
//! | `sessions` (`observe_sessions`) | 9.73 ms | 40.39 ms | 89.90 ms | 161.52 ms |
//! | `mcp_sessions` (`insights::sessions`, 4 repo sessions) | 11.90 ms | 16.03 ms | 32.16 ms | 36.49 ms |

mod common;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const SAMPLES: usize = 60;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const WARMUP: usize = 5;

/// One sample in this process, then exit.
///
/// `waylode-hook` is a new process per call, so the figure that matters is
/// the first scan, not a warm repeat inside one process. Launch this binary
/// once per sample with `GITPULSE_HOST_LOAD_ONCE=scan` (the sampler's full
/// table read), `sessions` (`observe_sessions`, what the hook's collision
/// guard pays), `mcp_sessions` (`insights::sessions` without git), or
/// `collision`. `GITPULSE_HOST_LOAD_REPO` is the repository the `collision`
/// and `mcp_sessions` samples read.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn one_shot() -> bool {
    let Ok(mode) = std::env::var("GITPULSE_HOST_LOAD_ONCE") else {
        return false;
    };
    match mode.as_str() {
        "scan" => {
            use waylode_lib::sysload::{ProcessScanner, ScanContext};
            let started = std::time::Instant::now();
            let mut fresh = ProcessScanner::os();
            let view = fresh.scan(&ScanContext::here());
            let us = started.elapsed().as_micros();
            println!(
                "once scan_us={us} ok={} processes={} sessions={}",
                view.ok,
                view.processes,
                view.sessions.len()
            );
        }
        "sessions" => {
            let started = std::time::Instant::now();
            match waylode_lib::sysload::observe_sessions() {
                Ok(sessions) => {
                    let us = started.elapsed().as_micros();
                    println!("once sessions_us={us} ok=true sessions={}", sessions.len());
                }
                Err(error) => {
                    let us = started.elapsed().as_micros();
                    println!("once sessions_us={us} ok=false error={error}");
                    std::process::exit(1);
                }
            }
        }
        "mcp_sessions" => {
            let repo = std::env::var("GITPULSE_HOST_LOAD_REPO").unwrap_or_else(|_| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").to_string())
            });
            if let Ok(preview) = waylode_lib::repository_trust::inspect(&repo) {
                let _ = waylode_lib::repository_trust::grant(&repo, &preview.identity, false);
            }
            let started = std::time::Instant::now();
            match waylode_lib::insights::sessions(&repo, None, &|_| None) {
                Ok(report) => {
                    let us = started.elapsed().as_micros();
                    println!(
                        "once mcp_sessions_us={us} ok={} total={} returned={} app_ok={}",
                        report.ok, report.total, report.returned, report.app_state.ok
                    );
                    if !report.ok {
                        std::process::exit(1);
                    }
                }
                Err(error) => {
                    let us = started.elapsed().as_micros();
                    println!("once mcp_sessions_us={us} ok=false error={error}");
                    std::process::exit(1);
                }
            }
        }
        "collision" => {
            let repo = std::env::var("GITPULSE_HOST_LOAD_REPO").unwrap_or_else(|_| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").to_string())
            });
            let started = std::time::Instant::now();
            let risk = waylode_lib::insights::collision_for_path(
                &repo,
                "src-tauri/src/sysload/procscan.rs",
                None,
            );
            let us = started.elapsed().as_micros();
            println!(
                "once collision_us={us} ok={} sessions_ok={} scanned={}",
                risk.ok, risk.sessions_ok, risk.scanned_worktrees
            );
        }
        other => {
            eprintln!("unknown GITPULSE_HOST_LOAD_ONCE={other}");
            std::process::exit(2);
        }
    }
    true
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() {
    if one_shot() {
        return;
    }
    use common::{interleave, measure, Case, Report, Sample};
    use waylode_lib::sysload::{
        Clock, OsSensor, ProcessScanner, ScanContext, Sensor, Snapshot, SnapshotWriter,
        WriterIdentity,
    };

    let mut report = Report::new("host_load");
    let ctx = ScanContext::here();
    let mut probe_scan = ProcessScanner::os();
    let view = probe_scan.scan(&ctx);
    assert!(
        view.ok,
        "the process table could not be read: {:?}",
        view.error
    );
    report.note(format!(
        "real process table: {} processes ({} other users', {} unreadable), {} agent sessions",
        view.processes,
        view.other_users,
        view.unreadable,
        view.sessions.len()
    ));

    let cold_samples = report.opts.samples(SAMPLES / 4);
    let warm_samples = report.opts.samples(SAMPLES);
    let warmup = report.opts.warmup(WARMUP);

    // Cold scan reads every process identity; fewer samples and ungated on
    // wall-clock because the live host process table size varies between runs.
    let cold_row = measure(
        Case::new("scan (cold)", || {
            let mut fresh = ProcessScanner::os();
            let view = fresh.scan(&ScanContext::here());
            assert!(view.ok, "cold scan failed: {:?}", view.error);
            Sample::default()
                .metric("processes", view.processes as f64)
                .metric("sessions", view.sessions.len() as f64)
        })
        .ungated(),
        cold_samples,
        warmup,
    );
    report.push(cold_row);

    let mut warm = ProcessScanner::os();
    warm.scan(&ctx);
    let dir = tempfile::tempdir().expect("temp dir");
    let mut sensor = OsSensor::new(dir.path());
    let snapshot_dir = tempfile::tempdir().expect("temp dir");
    let path = snapshot_dir
        .path()
        .join(waylode_lib::sysload::SNAPSHOT_FILE_NAME);
    let mut writer = SnapshotWriter::elect(snapshot_dir.path())
        .expect("elect")
        .expect("a fresh directory has no other writer");
    let snap = Snapshot::empty(Clock::now(), WriterIdentity::default(), true);

    let steady_rows = interleave(
        vec![
            Case::new("scan (warm)", || {
                let view = warm.scan(&ScanContext::here());
                assert!(view.ok, "warm scan failed: {:?}", view.error);
                Sample::default()
                    .metric("processes", view.processes as f64)
                    .metric("sessions", view.sessions.len() as f64)
            })
            .ungated(),
            Case::new("host probe", || {
                let sample = sensor.sample();
                std::hint::black_box(sample);
                Sample::default().counter("probes", 1)
            })
            .ungated(),
            Case::new("publish + read", || {
                writer.publish(&snap).expect("publish");
                let decoded = waylode_lib::sysload::read(&path).expect("decodes");
                std::hint::black_box(decoded);
                Sample::default().counter("ops", 1)
            }),
        ],
        warm_samples,
        warmup,
    );
    let tick = steady_rows[0].p95() + steady_rows[1].p95() + steady_rows[2].p95();
    report.note(format!(
        "steady-state tick (warm scan + probe + publish, p95 sum): {tick:.2?} of the 2 s cadence"
    ));
    report.extend(steady_rows);
    report.finish();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("no host-load sampler on this platform; nothing to measure");
}
