// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A command gate of a test's own, for a test whose subject is not the gate.

use std::fs;
use std::path::{Path, PathBuf};

/// Names the gate a run asks.
pub const GATE: &str = "WAYLODE_MANVI_BIN";

/// A `manvi serve` that allows everything, for a test of what a command does
/// once it may run.
pub fn allowing_gate(dir: &Path) -> PathBuf {
    gate_stub(dir, "allowing-gate", "")
}

/// [`allowing_gate`] with `answers`, `case` arms that are tried first.
pub fn gate_stub(dir: &Path, name: &str, answers: &str) -> PathBuf {
    let bin = dir.join(name);
    let script = format!(
        r#"#!/bin/sh
allow='{{"action":"allow","rule":"command.not_allowed","severity":"soft","reason":"ok","target":"","task_id":"","demoted":"","degraded":[]}}'
deny='{{"action":"deny","rule":"command.stand_in","severity":"hard","reason":"no","target":"","task_id":"","demoted":"","degraded":[]}}'
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  case "$line" in
{answers}    *) reply "$line" "$allow" ;;
  esac
done
"#
    );
    fs::write(&bin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}
