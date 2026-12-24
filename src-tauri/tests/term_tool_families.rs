// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-hook term` answers to `tools.json` as the MCP server does.

mod common;

use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

/// What `waylode-hook term list` says, under a `tools.json` holding `config`.
fn term_list_under(config: &str) -> String {
    common::unmetered_spawns();
    let logs = tempfile::tempdir().expect("log dir");
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = dir.path().join("tools.json");
    std::fs::write(&tools, config).expect("write tools.json");
    let out = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .args(["term", "list", "--repo"])
        .arg(dir.path())
        .env(waylode_lib::tool_config::TOOL_CONFIG_ENV, &tools)
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .output_locked()
        .expect("run waylode-hook");
    assert!(!out.status.success(), "nothing here can be listed");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_turned_off_terminal_family_refuses_the_term_command() {
    let off = term_list_under(r#"{"version":1,"mcp":{"terminal":false}}"#);
    assert!(off.contains("'terminal' tool family"), "{off}");
    // Left on, the call goes on to the next check.
    let on = term_list_under(r#"{"version":1}"#);
    assert!(!on.contains("tool family"), "{on}");
}
