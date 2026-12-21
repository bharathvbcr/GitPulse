// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What one host-load sampler tick costs, on this machine's real process
//! table.
//!
//! Run with `cargo bench --bench host_load` (or `-- --smoke` for CI). Uses the
//! shared harness in `benches/common/mod.rs` so `--smoke`, full mode, and
//! schema-1 JSON output (`--json <path>` / `GITPULSE_BENCH_JSON_DIR`) work
//! uniformly across all 33 benchmarks.
//!
//! Results are **real**: no fixture processes are started — the card caps a
//! fixture wave at 16 processes, so a ~1,000-process table is measured where
//! it already exists, and the row records how many processes it actually read
//! in `metrics` (process count varies across ticks, so it is a metric rather
//! than a gated work counter).
//!
//! Rows:
//! * `scan (cold)`: a fresh scanner, so every process's identity
//!   (`KERN_PROCARGS2` / `/proc`) is read.
//! * `scan (warm)`: the sampler's steady state — identities cached by pid and
//!   start time, so only footprints, disk writes and CPU are read per process.
//! * `scan (churn)`: a warm scanner seeing newly spawned low-CPU children on
//!   each tick.
//! * `host probe`: the host-wide sysctls / `/proc` readings, memory pressure,
//!   load, disk, thermal and power.
//! * `publish + read`: one snapshot write under the sequence lock and one
//!   reader decode, in a temp directory (time-gated).
//!
//! `GITPULSE_HOST_LOAD_ONCE=scan|sessions|mcp_sessions|collision` runs one sample
//! in this process and exits.

mod common;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use common::{measure, Case, Report, Sample};

/// One sample in this process, then exit.
///
/// `gitpulse-hook` is a new process per call, so the figure that matters is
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
    use waylode_lib::procguard::LockedSpawn;
    use waylode_lib::sysload::{
        Clock, OsSensor, ProcessScanner, ScanContext, Sensor, Snapshot, SnapshotWriter,
        WriterIdentity,
    };

    let mut report = Report::new("host_load");
    let samples = report.opts.samples(7);
    let warmup = report.opts.warmup(2);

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

    // Process-table scan times depend on how many processes happen to be running
    // on the host, so those rows gate on `ok=1` while recording process counts
    // as metrics. `publish + read` runs entirely in a temp dir and is time-gated.
    let cold_row = measure(
        Case::new("scan (cold)", || {
            let mut fresh = ProcessScanner::os();
            let v = fresh.scan(&ScanContext::here());
            assert!(v.ok, "cold process scan failed: {:?}", v.error);
            Sample::default()
                .counter("ok", u64::from(v.ok))
                .metric("processes", v.processes as f64)
                .metric("sessions", v.sessions.len() as f64)
        })
        .ungated(),
        samples,
        warmup,
    );

    let mut warm = ProcessScanner::os();
    warm.scan(&ctx);
    let warm_row = measure(
        Case::new("scan (warm)", move || {
            let v = warm.scan(&ScanContext::here());
            assert!(v.ok, "warm process scan failed: {:?}", v.error);
            Sample::default()
                .counter("ok", u64::from(v.ok))
                .metric("processes", v.processes as f64)
                .metric("sessions", v.sessions.len() as f64)
        })
        .ungated(),
        samples,
        warmup,
    );

    // Short-lived child churn: a warm scanner seeing newly spawned low-CPU
    // children on each tick. Uses `LockedSpawn` per clippy.toml.
    let mut churn = ProcessScanner::os();
    churn.scan(&ctx);
    let churn_row = measure(
        Case::new("scan (churn)", move || {
            let mut children: Vec<std::process::Child> = (0..4)
                .filter_map(|_| {
                    std::process::Command::new("/bin/sleep")
                        .arg("5")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn_locked()
                        .ok()
                })
                .collect();
            let spawned = children.len() as u64;
            let started = std::time::Instant::now();
            let v = churn.scan(&ScanContext::here());
            let elapsed = started.elapsed();
            for child in &mut children {
                let _ = child.kill();
                let _ = child.wait();
            }
            assert!(v.ok, "churn process scan failed: {:?}", v.error);
            Sample::default()
                .elapsed(elapsed)
                .counter("ok", u64::from(v.ok))
                .counter("churn_children", spawned)
                .metric("processes", v.processes as f64)
        })
        .ungated(),
        samples,
        warmup,
    );

    let dir = tempfile::tempdir().expect("temp dir");
    let mut sensor = OsSensor::new(dir.path());
    let probe_row = measure(
        Case::new("host probe", move || {
            let sample = std::hint::black_box(sensor.sample());
            let _ = sample;
            Sample::default().counter("sampled", 1)
        })
        .ungated(),
        samples,
        warmup,
    );

    let snapshot_dir = tempfile::tempdir().expect("temp dir");
    let path = snapshot_dir
        .path()
        .join(waylode_lib::sysload::SNAPSHOT_FILE_NAME);
    let mut writer = SnapshotWriter::elect(snapshot_dir.path())
        .expect("elect")
        .expect("a fresh directory has no other writer");
    let snap = Snapshot::empty(Clock::now(), WriterIdentity::default(), true);
    let publish_row = measure(
        Case::new("publish + read", move || {
            writer.publish(&snap).expect("publish");
            let decoded = waylode_lib::sysload::read(&path).expect("decodes");
            std::hint::black_box(decoded);
            Sample::default().counter("published", 1)
        }),
        samples,
        warmup,
    );

    let tick = warm_row.p95() + probe_row.p95() + publish_row.p95();
    report.note(format!(
        "steady-state tick (warm scan + probe + publish, p95 sum): {tick:.2?} of the 2 s cadence"
    ));

    report.extend(vec![cold_row, warm_row, churn_row, probe_row, publish_row]);
    report.finish();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("no host-load sampler on this platform; nothing to measure");
}
