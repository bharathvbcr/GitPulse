// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for `waylode-shell-gate` execution mode in `waylode-hook`.

#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::process::Command;

#[test]
fn shell_gate_blocks_denied_command_with_126_and_preserves_allowed_output_and_exit_code() {
    let hook = env!("CARGO_BIN_EXE_waylode-hook");
    let tmp = tempfile::tempdir().unwrap();
    let tools_json = tmp.path().join("tools.json");
    std::fs::write(
        &tools_json,
        r#"{"version":1,"agent_launch":{"command_deny_rules":["rm -rf /","echo forbidden-secret*"]}}"#,
    )
    .unwrap();

    // 1. Denied command via explicit `waylode-hook waylode-shell-gate sh -c`
    let marker = tmp.path().join("should-not-exist");
    let denied = Command::new(hook)
        .args([
            "waylode-shell-gate",
            "sh",
            "-c",
            &format!("echo forbidden-secret && touch {}", marker.display()),
        ])
        .current_dir(tmp.path())
        .env("WAYLODE_TOOL_CONFIG", &tools_json)
        .env_remove("WAYLODE_SHELL_GATE_ACTIVE")
        .output()
        .expect("spawn waylode-shell-gate for denied command");

    assert_eq!(
        denied.status.code(),
        Some(126),
        "expected exit code 126, got {:?}; stderr: {}",
        denied.status.code(),
        String::from_utf8_lossy(&denied.stderr)
    );
    assert!(
        !marker.exists(),
        "denied command must never execute the real shell"
    );
    let denied_stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_stderr.contains("waylode-shell-gate:") && denied_stderr.contains("forbidden-secret"),
        "expected clear refusal on stderr, got: {denied_stderr}"
    );

    // 2. Denied command via `waylode-shell-gate` symlink (as SHELL)
    let shim = tmp.path().join("waylode-shell-gate");
    symlink(hook, &shim).unwrap();
    let denied_via_symlink = Command::new(&shim)
        .args(["-c", "rm -rf /"])
        .current_dir(tmp.path())
        .env("WAYLODE_TOOL_CONFIG", &tools_json)
        .env("WAYLODE_SHELL_GATE_REAL_SHELL", "/bin/sh")
        .env_remove("WAYLODE_SHELL_GATE_ACTIVE")
        .output()
        .expect("spawn waylode-shell-gate symlink for denied command");
    assert_eq!(denied_via_symlink.status.code(), Some(126));

    // 3. Allowed command preserves stdout, stderr, and custom exit code
    let allowed = Command::new(&shim)
        .args([
            "-c",
            "printf 'out-line\\n'; printf 'err-line\\n' >&2; exit 42",
        ])
        .current_dir(tmp.path())
        .env("WAYLODE_TOOL_CONFIG", &tools_json)
        .env("WAYLODE_SHELL_GATE_REAL_SHELL", "/bin/sh")
        .env_remove("WAYLODE_SHELL_GATE_ACTIVE")
        .output()
        .expect("spawn waylode-shell-gate for allowed command");
    assert_eq!(allowed.status.code(), Some(42));
    assert_eq!(String::from_utf8_lossy(&allowed.stdout), "out-line\n");
    assert_eq!(String::from_utf8_lossy(&allowed.stderr), "err-line\n");

    // 4. Recursion sentinel (`WAYLODE_SHELL_GATE_ACTIVE=1`) delegates directly
    let sentinel = Command::new(&shim)
        .args(["-c", "echo forbidden-secret"])
        .current_dir(tmp.path())
        .env("WAYLODE_TOOL_CONFIG", &tools_json)
        .env("WAYLODE_SHELL_GATE_REAL_SHELL", "/bin/sh")
        .env("WAYLODE_SHELL_GATE_ACTIVE", "1")
        .output()
        .expect("spawn waylode-shell-gate with active sentinel");
    assert_eq!(sentinel.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&sentinel.stdout).trim(),
        "forbidden-secret"
    );
}
