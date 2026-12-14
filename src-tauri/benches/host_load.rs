//! What one host-load sampler tick costs, on this machine's real process table.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench host_load`
//! (or append `-- --smoke` for 3 bounded samples per row). Runs on the shared
//! `benches/common` harness so it supports `--smoke`, `--json`,
//! `GITPULSE_BENCH_JSON_DIR`, host-load start/end snapshots, deterministic work
//! counters, and `scripts/bench-compare.mjs`.
//!
//! Results are **real**: no fixture processes are started, so the row reports
//! how many processes were actually read as a metric. All wall-clock rows are
//! marked `.ungated()` (`time_gated: false`) because process-table size and OS
//! scheduler noise vary across runners, while deterministic work counters
//! (`scan_ok`, `probe_sampled`, `decoded_ok`, `record_bytes`) remain gated.
//!
//! `GITPULSE_HOST_LOAD_ONCE=scan|sessions|mcp_sessions|collision` runs one
//! sample in this process and exits (preserving one-shot CLI/MCP measurement).

mod common;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use common::{interleave, measure, Case, Report, Sample};

#[cfg(any(target_os = "macos", target_os = "linux"))]
const COLD_SAMPLES: usize = 15;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const COLD_WARMUP: usize = 2;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const STEADY_SAMPLES: usize = 60;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const STEADY_WARMUP: usize = 5;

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
    use waylode_lib::sysload::{
        Clock, OsSensor, ProcessScanner, ScanContext, Sensor, Snapshot, SnapshotWriter,
        WriterIdentity, RECORD_LEN, SNAPSHOT_FILE_NAME,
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

    let cold_samples = report.opts.samples(COLD_SAMPLES);
    let cold_warmup = report.opts.warmup(COLD_WARMUP);
    let steady_samples = report.opts.samples(STEADY_SAMPLES);
    let steady_warmup = report.opts.warmup(STEADY_WARMUP);

    // Cold scan: fresh scanner reads every process identity.
    let cold_row = measure(
        Case::new("scan (cold)", || {
            let mut fresh = ProcessScanner::os();
            let scan = std::hint::black_box(fresh.scan(&ScanContext::here()));
            assert!(scan.ok, "cold scan failed: {:?}", scan.error);
            Sample::default()
                .counter("scan_ok", u64::from(scan.ok))
                .metric("processes", scan.processes as f64)
                .metric("sessions", scan.sessions.len() as f64)
        })
        .ungated(),
        cold_samples,
        cold_warmup,
    );
    report.push(cold_row);

    // Steady-state tick components interleaved so load drift lands equally.
    let mut warm = ProcessScanner::os();
    warm.scan(&ctx);

    let probe_dir = tempfile::tempdir().expect("temp dir for sensor");
    let mut sensor = OsSensor::new(probe_dir.path());

    let snapshot_dir = tempfile::tempdir().expect("temp dir for snapshot");
    let snapshot_path = snapshot_dir.path().join(SNAPSHOT_FILE_NAME);
    let mut writer = SnapshotWriter::elect(snapshot_dir.path())
        .expect("elect")
        .expect("a fresh directory has no other writer");
    let snap = Snapshot::empty(Clock::now(), WriterIdentity::default(), true);

    let steady_rows = interleave(
        vec![
            Case::new("scan (warm)", move || {
                let scan = std::hint::black_box(warm.scan(&ScanContext::here()));
                assert!(scan.ok, "warm scan failed: {:?}", scan.error);
                Sample::default()
                    .counter("scan_ok", u64::from(scan.ok))
                    .metric("processes", scan.processes as f64)
                    .metric("sessions", scan.sessions.len() as f64)
            })
            .ungated(),
            Case::new("host probe", move || {
                let host = std::hint::black_box(sensor.sample());
                let mut sample = Sample::default().counter("probe_sampled", 1);
                if let Some(load) = host.load.value() {
                    sample = sample.metric("load1", load[0]);
                }
                if let Some(swap) = host.swap_used.value() {
                    sample = sample.metric("swap_mib", swap as f64 / (1024.0 * 1024.0));
                }
                sample
            })
            .ungated(),
            Case::new("publish + read", move || {
                writer.publish(&snap).expect("publish");
                let decoded = std::hint::black_box(
                    waylode_lib::sysload::read(&snapshot_path).expect("decodes"),
                );
                let ok = decoded.version == snap.version;
                assert!(ok, "decoded snapshot version mismatch");
                Sample::default()
                    .counter("decoded_ok", u64::from(ok))
                    .counter("record_bytes", RECORD_LEN as u64)
            })
            .ungated(),
        ],
        steady_samples,
        steady_warmup,
    );

    let tick_p95 = steady_rows[0].p95() + steady_rows[1].p95() + steady_rows[2].p95();
    report.note(format!(
        "steady-state tick (warm scan + probe + publish, p95 sum): {tick_p95:.2?} of the 2 s cadence"
    ));
    report.extend(steady_rows);
    report.finish();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("no host-load sampler on this platform; nothing to measure");
}
