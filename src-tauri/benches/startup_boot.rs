//! Startup boot timing harness: compares baseline uncoalesced static boot
//! calls (6 separate IPC-equivalent builders + synchronous `ModsState::load_default`)
//! against the coalesced `cmd_boot_snapshot` builder (`build_boot_snapshot_standalone`
//! + `ModsState::deferred`).
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench startup_boot -- --smoke`

mod common;

use common::{interleave, require_no_failed_facets, Case, Report, Sample};
use std::hint::black_box;
use waylode_lib::commands::boot::{
    build_boot_snapshot_standalone, build_user_config_snapshot, safe_mode_status,
    BootWindowStateSnapshot,
};
use waylode_lib::desktop::{accessibility, take_pending_open_from_state, DesktopState};
use waylode_lib::host_platform::HostPlatform;
use waylode_lib::mods::ModsState;
use waylode_lib::tool_config;

fn main() {
    let mut report = Report::new("startup_boot");
    let rounds = report.opts.samples(15);
    let warmup = report.opts.warmup(3);

    report.note(
        "Interleaved A/B comparison of baseline uncoalesced static boot reads (6 IPCs + sync ModsState::load_default) vs coalesced cmd_boot_snapshot (1 IPC + ModsState::deferred).",
    );

    let desktop = DesktopState::default();

    // Noise floor: measure an empty closure so readers can separate real work
    // from harness/clock overhead.
    let noise_case = Case::new("noise_floor", || {
        let x = black_box(42u64);
        Sample::default()
            .counter("ipc_count", 0)
            .metric("sentinel", x as f64)
    })
    .ungated();

    // Baseline: 6 separate IPC-equivalent static boot reads + sync ModsState::load_default.
    let baseline_case = Case::new("baseline_uncoalesced_boot", || {
        let mods = ModsState::load_default();
        assert!(mods.is_loaded());

        let safe = safe_mode_status();
        let pending = take_pending_open_from_state(&desktop);
        let tools = tool_config::view().expect("tool_config::view");
        let features = tool_config::features_view();
        let window_state = BootWindowStateSnapshot {
            host_platform: HostPlatform::detect(),
            accessibility_display: accessibility::current_without_observer(),
            idle_memory: desktop.hibernation.status(),
        };
        let user_cfg = build_user_config_snapshot().expect("build_user_config_snapshot");

        let bytes = serde_json::to_vec(&safe).unwrap().len()
            + serde_json::to_vec(&pending).unwrap().len()
            + serde_json::to_vec(&tools).unwrap().len()
            + serde_json::to_vec(&features).unwrap().len()
            + serde_json::to_vec(&window_state).unwrap().len()
            + serde_json::to_vec(&user_cfg).unwrap().len();
        black_box(bytes);

        Sample::default()
            .counter("ipc_count", 6)
            .counter("sync_mods_loaded", 1)
            .metric("payload_bytes", bytes as f64)
    });

    // Coalesced: 1 IPC (`cmd_boot_snapshot` builder) + deferred `ModsState::deferred()`.
    let coalesced_case = Case::new("coalesced_boot_snapshot", || {
        let mods = ModsState::deferred();
        assert!(!mods.is_loaded());

        let snapshot = build_boot_snapshot_standalone(&desktop);
        let value = serde_json::to_value(&snapshot).expect("snapshot serializes");
        let passed = require_no_failed_facets("coalesced_boot_snapshot", &value);
        assert_eq!(passed, 6, "all 6 boot snapshot sections must succeed");

        let bytes = serde_json::to_vec(&snapshot).unwrap().len();
        black_box(bytes);

        Sample::default()
            .counter("ipc_count", 1)
            .counter("sync_mods_loaded", 0)
            .metric("payload_bytes", bytes as f64)
    });

    let rows = interleave(
        vec![noise_case, baseline_case, coalesced_case],
        rounds,
        warmup,
    );

    // Emit explicit spread summary so min-of-N, spread, noise floor, and IPC
    // count are immediately readable alongside the standard Report table.
    for row in &rows {
        let spread_ns = row.max().as_nanos().saturating_sub(row.min().as_nanos());
        let ipcs = row.counters.get("ipc_count").copied().unwrap_or(0);
        report.note(format!(
            "{}: min={:.2?}, p50={:.2?}, max={:.2?}, spread={:.2?}, ipc_count={}",
            row.name,
            row.min(),
            row.p50(),
            row.max(),
            std::time::Duration::from_nanos(u64::try_from(spread_ns).unwrap_or(u64::MAX)),
            ipcs,
        ));
    }

    report.extend(rows);
    report.finish();
}
