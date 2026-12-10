#![cfg(unix)]
//! Integration tests for `waylode-hook shell-proxy` executing the real binary.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const FAKE_GATE_MANVI: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  case "$line" in
    *'--force'*|*'/bin/rm'*) reply "$line" '{"action":"deny","rule":"command.destructive","severity":"hard","reason":"Destructive or force-push command refused by policy.","target":"blocked","task_id":"host-scope","demoted":"","degraded":[]}' ;;
    *) reply "$line" '{"action":"allow","rule":"command.allowed","severity":"soft","reason":"allowed","target":"ok","task_id":"host-scope","demoted":"","degraded":[]}' ;;
  esac
done
"#;

fn install_fake_manvi(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("fake-manvi");
    std::fs::write(&script, FAKE_GATE_MANVI).expect("write fake manvi");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn hook_bin() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-hook")
}

#[test]
fn shell_proxy_blocks_destructive_command_and_allows_safe_command() {
    let dir = tempfile::tempdir().unwrap();
    let manvi = install_fake_manvi(dir.path());
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // 1. Blocked command: /bin/rm -rf /tmp/test && git push --force
    let blocked = Command::new(hook_bin())
        .args([
            "shell-proxy",
            "-c",
            "/bin/rm -rf /tmp/test && git push --force",
        ])
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("WAYLODE_MANVI_BIN", &manvi)
        .env("WAYLODE_REAL_SHELL", "/bin/sh")
        .env_remove("WAYLODE_SHELL_PROXY_ACTIVE")
        .output()
        .expect("run waylode-hook shell-proxy (blocked)");
    assert!(
        !blocked.status.success(),
        "expected non-zero exit for blocked command, got {:?}\nstdout: {}\nstderr: {}",
        blocked.status,
        String::from_utf8_lossy(&blocked.stdout),
        String::from_utf8_lossy(&blocked.stderr),
    );
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        stderr.contains("blocked:") && stderr.contains("Destructive or force-push"),
        "expected policy refusal on stderr, got: {stderr}"
    );

    // 2. Allowed command: echo ok
    let allowed = Command::new(hook_bin())
        .args(["shell-proxy", "-c", "echo ok"])
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("WAYLODE_MANVI_BIN", &manvi)
        .env("WAYLODE_REAL_SHELL", "/bin/sh")
        .env_remove("WAYLODE_SHELL_PROXY_ACTIVE")
        .output()
        .expect("run waylode-hook shell-proxy (allowed)");
    assert_eq!(
        allowed.status.code(),
        Some(0),
        "expected exit 0, got {:?}\nstderr: {}",
        allowed.status,
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&allowed.stdout).trim(), "ok");

    // 3. Symlink invocation (`waylode-shell-proxy -c "echo via-symlink"`) works identically.
    let proxy_link = dir.path().join("waylode-shell-proxy");
    std::os::unix::fs::symlink(hook_bin(), &proxy_link).unwrap();
    let via_link = Command::new(&proxy_link)
        .args(["-c", "echo via-symlink"])
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("WAYLODE_MANVI_BIN", &manvi)
        .env("WAYLODE_REAL_SHELL", "/bin/sh")
        .env_remove("WAYLODE_SHELL_PROXY_ACTIVE")
        .output()
        .expect("run waylode-shell-proxy symlink");
    assert_eq!(via_link.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&via_link.stdout).trim(),
        "via-symlink"
    );

    // 4. Recursion guard (`WAYLODE_SHELL_PROXY_ACTIVE=1`) passes straight through without re-gating.
    let nested = Command::new(&proxy_link)
        .args(["-c", "echo nested-ok"])
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("WAYLODE_REAL_SHELL", "/bin/sh")
        .env("WAYLODE_SHELL_PROXY_ACTIVE", "1")
        .output()
        .expect("run nested waylode-shell-proxy");
    assert_eq!(nested.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&nested.stdout).trim(), "nested-ok");
}
