// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Regression tests for `fleet_coordination_production` configuration and
//! deterministic scratch verification (`verify_in_scratch = true`).
//!
//! Fails if `fleet_coordination_production.rs` bypasses production `SpawnGate`
//! throttling (`run_process_with_unlimited_spawn_rate`) or disables
//! `verify_in_scratch`.

#[path = "../benches/common/mod.rs"]
mod common;
#[path = "../benches/fleet_common/mod.rs"]
mod fleet_common;

use std::path::Path;

use fleet_common::{build_waylode_fixture, run_waylode_arm};

#[test]
fn fleet_coordination_production_does_not_bypass_spawn_gate_and_enables_verify_in_scratch() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src =
        std::fs::read_to_string(manifest_dir.join("benches/fleet_coordination_production.rs"))
            .expect("read fleet_coordination_production.rs");

    // Strip comment lines so comments explaining why the bypass is omitted do
    // not trip the assertion, while any active call fails immediately.
    let code: String = src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        !code.contains("run_process_with_unlimited_spawn_rate"),
        "fleet_coordination_production.rs must NOT call run_process_with_unlimited_spawn_rate()"
    );
    assert!(
        code.contains("build_waylode_fixture(n, true)"),
        "fleet_coordination_production.rs must build Waylode fixtures with deterministic verification hook"
    );
    assert!(
        code.contains("run_waylode_arm(&scale.waylode, true)"),
        "fleet_coordination_production.rs must run Waylode arm with verify_in_scratch = true"
    );
    assert!(
        code.contains("PRODUCTION_SPAWN_BURST: u64 = 192")
            && code.contains("PRODUCTION_SPAWN_PER_SEC: u64 = 8"),
        "fleet_coordination_production.rs must record production SpawnGate limits (192 burst, 8/s)"
    );
}

#[test]
fn fleet_common_runs_waylode_arm_with_verify_in_scratch_enabled_on_10_branches() {
    let fixture = build_waylode_fixture(10, true);
    assert!(
        fixture.main.join(".waylode/ci.toml").is_file(),
        "production fixture must commit .waylode/ci.toml"
    );
    assert!(
        fixture.main.join("Makefile").is_file(),
        "production fixture must commit deterministic Makefile verify hook"
    );

    let outcome = run_waylode_arm(&fixture, true);
    assert_eq!(outcome.attributed_commits, 10);
    assert_eq!(outcome.lanes_updated, 10);
    assert_eq!(outcome.landed_branches, 8);
    assert_eq!(outcome.lost_or_conflicting_work, 2);
    assert!(outcome.collisions_caught_before_landing > 0);
}
