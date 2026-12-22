// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which Manvi a test run asks. A run that names a build in
//! `WAYLODE_MANVI_BIN` or `GITPULSE_MANVI_BIN` prints the path and revision the
//! production lookup finds, and fails if that is not the build it named.
//!
//! Naming none is the ordinary developer run, and this says so. A release run
//! sets `GITPULSE_REQUIRE_MANVI=1`, which makes that a failure.

mod common;

use std::io::Write as _;
use waylode_lib::harness::sidecar::{resolve_binary, resolve_binary_absence};
use waylode_lib::procguard::LockedSpawn;

/// Past libtest's capture, which hides what a passing test prints.
fn say(line: &str) {
    writeln!(std::io::stderr(), "{line}").expect("write to stderr");
}

#[test]
fn the_manvi_that_answers_is_the_one_that_was_named() {
    common::unmetered_spawns();
    let _serial = common::env::env_serial();
    let Some((name, named)) = common::env::manvi_under_test() else {
        let names = common::env::MANVI_UNDER_TEST_ENVS.join(" nor ");
        assert_ne!(
            std::env::var("GITPULSE_REQUIRE_MANVI").as_deref(),
            Ok("1"),
            "GITPULSE_REQUIRE_MANVI=1, but neither {names} names a build"
        );
        say(&format!(
            "manvi under test: NOT CHECKED, neither {names} is set"
        ));
        return;
    };
    for other in common::env::MANVI_UNDER_TEST_ENVS {
        let path = std::env::var(other).unwrap_or_default();
        assert!(
            path.is_empty() || path == named,
            "{name} names {named} but {other} names {path}: only the first is asked"
        );
    }
    let resolved = resolve_binary().unwrap_or_else(|| panic!("{}", resolve_binary_absence()));
    let real = |path: &str| std::fs::canonicalize(path).expect("the binary's real path");
    assert_eq!(
        real(&resolved),
        real(&named),
        "{name} names {named}, but the code resolves {resolved}"
    );
    let output = std::process::Command::new(&resolved)
        .args(["version", "--json"])
        .output_locked()
        .expect("run manvi version");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{resolved} version --json: {stdout}"
    );
    let version: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{resolved} does not report a version: {e}: {stdout}"));
    let field = |key: &str| {
        version[key]
            .as_str()
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| panic!("{resolved} reports no {key}: {stdout}"))
    };
    say(&format!(
        "manvi under test: {resolved} (from {name}), revision {} ({})",
        field("revision"),
        field("tree_state")
    ));
}
