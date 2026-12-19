// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Startup boot latency benchmark: compares both
//! 1. Baseline synchronous pre-WebView disk setup (`ModRegistry::load` +
//!    `repository_trust::migrate_store`) vs. deferred setup (`ModsState::empty_at`).
//! 2. Baseline uncoalesced static boot reads (6 separate IPC-equivalent builders)
//!    vs. coalesced `cmd_boot_snapshot` (`build_boot_snapshot_standalone`).
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench startup_boot -- --smoke`
//!
//! Uses `common::interleave` (rotating A/B rounds) and `common::Report`
//! (min-of-N, p50, p95, max, spread, host-load snapshot, and deterministic work
//! counters) against a hermetic fixture with installed mods and trust records.

mod common;

use common::{interleave, require_no_failed_facets, Case, Report, Sample};
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::Instant;
use waylode_lib::commands::boot::{
    build_boot_snapshot_standalone, build_user_config_snapshot, safe_mode_status,
    BootWindowStateSnapshot,
};
use waylode_lib::desktop::{accessibility, take_pending_open_from_state, DesktopState};
use waylode_lib::host_platform::HostPlatform;
use waylode_lib::mods::registry::ModRegistry;
use waylode_lib::mods::ModsState;
use waylode_lib::repository_trust;
use waylode_lib::tool_config;

const FIXTURE_MODS: usize = 8;
const FIXTURE_TRUST_RECORDS: usize = 16;

fn seed_mods_fixture(mods_dir: &Path) {
    fs::create_dir_all(mods_dir).expect("create mods fixture dir");
    fs::write(
        mods_dir.join("state.json"),
        r#"{"enabled":{},"consent_hashes":{}}"#,
    )
    .expect("write state.json");
    for i in 0..FIXTURE_MODS {
        let dir = mods_dir.join(format!("mod-{i:02}"));
        fs::create_dir_all(&dir).expect("create mod dir");
        fs::write(
            dir.join("manifest.json"),
            format!(
                r#"{{"schema":"waylode-mod/1","id":"mod-{i:02}","name":"Bench Mod {i}","version":"0.1.0","css_file":"style.css"}}"#
            ),
        )
        .expect("write manifest.json");
        fs::write(
            dir.join("style.css"),
            format!(":root {{ --bench-mod-{i}: 1; }}\n"),
        )
        .expect("write style.css");
    }
}

fn seed_trust_fixture(trust_dir: &Path) {
    fs::create_dir_all(trust_dir).expect("create trust fixture dir");
    for i in 0..FIXTURE_TRUST_RECORDS {
        let path = trust_dir.join(format!("bench-record-{i:02}.json"));
        fs::write(&path, r#"{"not_a_grant":true}"#).expect("write trust fixture file");
    }
}

fn measure_noise_floor_ns() -> u128 {
    (0..32)
        .map(|_| {
            let t0 = Instant::now();
            black_box(0u64);
            t0.elapsed().as_nanos()
        })
        .min()
        .unwrap_or(0)
}

fn main() {
    let mut report = Report::new("startup_boot");
    let temp = tempfile::tempdir().expect("temp dir");
    let mods_dir = temp.path().join("mods");
    let trust_dir = temp.path().join("repository-trust-v1");
    seed_mods_fixture(&mods_dir);
    seed_trust_fixture(&trust_dir);

    let noise_floor_ns = measure_noise_floor_ns();
    report.note(format!(
        "4-tab cold launch pre-WebView setup ({FIXTURE_MODS} mods, {FIXTURE_TRUST_RECORDS} trust entries) + cmd_boot_snapshot coalescing; timer noise floor = {noise_floor_ns} ns"
    ));

    let desktop = DesktopState::default();

    let mods_for_baseline = mods_dir.clone();
    let trust_for_baseline = trust_dir.clone();
    let baseline = Case::new("baseline: sync pre-WebView setup", move || {
        let started = Instant::now();
        let reg = ModRegistry::load(&mods_for_baseline);
        let _ = repository_trust::migrate_store(&trust_for_baseline);
        let elapsed = started.elapsed();
        black_box(&reg.root_dir);
        Sample::default()
            .counter("sync_disk_tasks", 2)
            .counter("fixture_mods", FIXTURE_MODS as u64)
            .counter("fixture_trust_entries", FIXTURE_TRUST_RECORDS as u64)
            .metric("noise_floor_ns", noise_floor_ns as f64)
            .elapsed(elapsed)
    });

    let mods_for_postfix = mods_dir.clone();
    let post_fix = Case::new("post-fix: deferred pre-WebView setup", move || {
        let started = Instant::now();
        let state = ModsState::empty_at(mods_for_postfix.clone());
        let elapsed = started.elapsed();
        black_box(&state);
        Sample::default()
            .counter("sync_disk_tasks", 0)
            .counter("fixture_mods", FIXTURE_MODS as u64)
            .counter("fixture_trust_entries", FIXTURE_TRUST_RECORDS as u64)
            .metric("noise_floor_ns", noise_floor_ns as f64)
            .elapsed(elapsed)
    });

    // Baseline: 6 separate IPC-equivalent static boot reads.
    let baseline_ipc = Case::new("baseline_uncoalesced_boot", || {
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
            .metric("payload_bytes", bytes as f64)
    });

    // Coalesced: 1 IPC (`cmd_boot_snapshot` builder).
    let coalesced_ipc = Case::new("coalesced_boot_snapshot", || {
        let snapshot = build_boot_snapshot_standalone(&desktop);
        let value = serde_json::to_value(&snapshot).expect("snapshot serializes");
        let passed = require_no_failed_facets("coalesced_boot_snapshot", &value);
        assert_eq!(passed, 6, "all 6 boot snapshot sections must succeed");

        let bytes = serde_json::to_vec(&snapshot).unwrap().len();
        black_box(bytes);

        Sample::default()
            .counter("ipc_count", 1)
            .metric("payload_bytes", bytes as f64)
    });

    let rows = interleave(
        vec![baseline, post_fix, baseline_ipc, coalesced_ipc],
        report.opts.samples(20),
        report.opts.warmup(3),
    );
    report.extend(rows);
    report.finish();
}
