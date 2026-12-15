//! What one host-load sampler tick costs, on this machine's real process
//! table.
//!
//! Run with `cargo bench --bench host_load`. Uses the shared harness in
//! `benches/common` (`--smoke`, `--json`, host-load snapshot, schema-1 JSON).
//!
//! `GITPULSE_HOST_LOAD_ONCE=scan|sessions|mcp_sessions|collision` runs one sample
//! in this process and exits. `waylode-hook` and `waylode_sessions` inspect
//! a cold process scan, so those are the figures for CLI/MCP one-shot callers;
//! the rows below reuse one process.

mod common;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const SAMPLES: usize = 60;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const WARMUP: usize = 5;

/// One sample in this process, then exit.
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
    let cold_samples = report.opts.samples(SAMPLES / 4);
    let samples = report.opts.samples(SAMPLES);
    let warmup = report.opts.warmup(WARMUP);

    let ctx = ScanContext::here();
    let mut probe_scan = ProcessScanner::os();
    let view = probe_scan.scan(&ctx);
    assert!(
        view.ok,
        "the process table could not be read: {:?}",
        view.error
    );
    report.note(format!(
        "real: {} processes in the table ({} other users', {} unreadable), {} agent sessions",
        view.processes,
        view.other_users,
        view.unreadable,
        view.sessions.len()
    ));

    // A cold scan reads every identity; fewer samples, it is the slow one.
    report.push(measure(
        Case::new("scan (cold)", || {
            let mut fresh = ProcessScanner::os();
            let v = fresh.scan(&ScanContext::here());
            assert!(v.ok, "cold scan failed: {:?}", v.error);
            std::hint::black_box(&v);
            Sample::default().metric("processes", v.processes as f64)
        })
        .ungated(),
        cold_samples,
        warmup,
    ));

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

    report.extend(interleave(
        vec![
            Case::new("scan (warm)", move || {
                let v = warm.scan(&ScanContext::here());
                assert!(v.ok, "warm scan failed: {:?}", v.error);
                std::hint::black_box(&v);
                Sample::default().metric("processes", v.processes as f64)
            })
            .ungated(),
            Case::new("host probe", move || {
                std::hint::black_box(sensor.sample());
                Sample::default()
            })
            .ungated(),
            Case::new("publish + read", move || {
                writer.publish(&snap).expect("publish");
                std::hint::black_box(waylode_lib::sysload::read(&path).expect("decodes"));
                Sample::default().counter("snapshots", 1)
            }),
        ],
        samples,
        warmup,
    ));

    report.finish();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    let mut report = common::Report::new("host_load");
    report.note("no host-load sampler on this platform; nothing to measure");
    report.push(common::measure(
        common::Case::new("unsupported platform", || common::Sample::default()).ungated(),
        1,
        0,
    ));
    report.finish();
}
