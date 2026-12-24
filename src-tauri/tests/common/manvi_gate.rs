// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which Manvi judges a test's git commands, for suites whose subject is not
//! Manvi's answer.
//!
//! A program outside the crate has no route to mark a command as Waylode's own,
//! so what it lands is judged as anyone's command is, and the Manvi installed on
//! the machine would decide a test about landing.

// Each suite uses the half it needs.
#![allow(dead_code)]

use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

/// Runs `test` in a process of its own in which no Manvi can be found. Call it
/// first:
///
/// ```ignore
/// if !manvi_gate::runs_without_manvi("the_name_of_this_test") {
///     return;
/// }
/// ```
///
/// It answers `true` in that process, where the body runs. In the process that
/// asked it answers `false` once the other one has passed, and fails with the
/// other one's own output when it has not, or when `test` names no test.
///
/// A process rather than an environment guard, because the library keeps the
/// `manvi` it started for as long as the program lives: another test of the
/// same program may have started one already, and may still need it.
pub fn runs_without_manvi(test: &str) -> bool {
    if std::env::var("GITPULSE_TEST_WITHOUT_MANVI").as_deref() == Ok(test) {
        let found = waylode_lib::harness::HarnessStatus::probe();
        assert!(!found.available, "{test} was to run without a Manvi");
        return true;
    }
    let output = Command::new(std::env::current_exe().expect("this test program"))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env("GITPULSE_TEST_WITHOUT_MANVI", test)
        .env(
            "WAYLODE_MANVI_BIN",
            std::env::temp_dir().join("no-manvi-for-this-test"),
        )
        .env_remove("GITPULSE_MANVI_BIN")
        .output_locked()
        .expect("run the test in a process of its own");
    let said = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && said.contains("test result: ok. 1 passed;"),
        "{test} did not pass in a process of its own ({}):\n{said}",
        output.status
    );
    // What the body printed (a measurement, say) belongs to this test's output.
    print!("{said}");
    false
}

/// A stand-in for `manvi`, written into `dir`: it refuses the commands that
/// contain `refused`, with [`STAND_IN_REASON`], and allows every other one as
/// the host posture does.
#[cfg(unix)]
pub fn stand_in(dir: &std::path::Path, name: &str, refused: Option<&str>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let refuse = refused.map_or(String::new(), |text| {
        format!(
            r#"    *'{text}'*) reply "$line" '{{"action":"deny","rule":"test.stand_in","severity":"hard","reason":"{STAND_IN_REASON}","target":"x","task_id":"host-scope","demoted":"","degraded":[]}}' ;;"#
        )
    });
    let script = format!(
        r#"#!/bin/sh
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  case "$line" in
{refuse}
    *) reply "$line" '{{"action":"allow","rule":"command.not_allowed","severity":"soft","reason":"not listed","target":"x","task_id":"host-scope","demoted":"serve.posture=host: allowlist not enforced","degraded":[]}}' ;;
  esac
done
"#
    );
    let path = dir.join(name);
    std::fs::write(&path, script).expect("write the stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The reason [`stand_in`] gives, so a test can tell its answer from any other.
pub const STAND_IN_REASON: &str = "refused by the stand-in of this test";
