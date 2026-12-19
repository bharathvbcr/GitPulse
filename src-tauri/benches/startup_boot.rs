//! Pre-WebView startup latency benchmark: baseline synchronous disk setup vs.
//! post-fix deferred setup.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench startup_boot -- --smoke`
//!
//! Uses `common::interleave` (rotating A/B rounds) and `common::Report`
//! (min-of-N, p50, p95, max, spread, host-load snapshot, and deterministic work
//! counters) against a hermetic fixture with installed mods and trust records.

mod common;

use common::{interleave, Case, Report, Sample};
use std::fs;
use std::path::Path;
use std::time::Instant;
use waylode_lib::mods::registry::ModRegistry;
use waylode_lib::mods::ModsState;
use waylode_lib::repository_trust;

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
            std::hint::black_box(0u64);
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
        "4-tab cold launch pre-WebView setup fixture ({FIXTURE_MODS} mods, {FIXTURE_TRUST_RECORDS} trust entries); timer noise floor = {noise_floor_ns} ns"
    ));

    let mods_for_baseline = mods_dir.clone();
    let trust_for_baseline = trust_dir.clone();
    let baseline = Case::new("baseline: sync pre-WebView setup", move || {
        let started = Instant::now();
        let reg = ModRegistry::load(&mods_for_baseline);
        let _ = repository_trust::migrate_store(&trust_for_baseline);
        let elapsed = started.elapsed();
        std::hint::black_box(&reg.root_dir);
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
        std::hint::black_box(&state);
        Sample::default()
            .counter("sync_disk_tasks", 0)
            .counter("fixture_mods", FIXTURE_MODS as u64)
            .counter("fixture_trust_entries", FIXTURE_TRUST_RECORDS as u64)
            .metric("noise_floor_ns", noise_floor_ns as f64)
            .elapsed(elapsed)
    });

    let rows = interleave(
        vec![baseline, post_fix],
        report.opts.samples(20),
        report.opts.warmup(3),
    );
    report.extend(rows);
    report.finish();
}
