//! End-to-end tests for the `gate-bin` PATH wrapper (`hooks::gate_wrapper`).
//!
//! Spawns the real `waylode-hook` binary through `<config>/gate-bin/{git,rm}`
//! symlinks against a fake Manvi policy sidecar, verifying:
//! - Blocked destructive commands (`git push --force`, `rm -rf /`) exit
//!   non-zero with the policy refusal message and never run the real binary.
//! - Safe commands (`git status`) pass through to the real binary with
//!   `WAYLODE_GATE_HELD=1` set (preventing exec loops).
//! - Spawned agent launchers (`codex`, `grok`, `agy`, `claude`, `manvi`) get
//!   `gate-bin` first on `PATH`, while plain shell tabs do not.

#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use waylode_lib::hooks::gate_env::{self, BIN_ENV, HELD_ENV};
use waylode_lib::hooks::gate_wrapper;

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

const FAKE_GATE_MANVI: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  case "$line" in
    *'--force'*) reply "$line" '{"action":"deny","rule":"command.force_push","severity":"hard","reason":"Force pushes are not allowed.","target":"git push --force","task_id":"host-scope","demoted":"","degraded":[]}' ;;
    *'rm -rf /'*) reply "$line" '{"action":"deny","rule":"command.destructive_rm","severity":"hard","reason":"Destructive recursive removal is not allowed.","target":"rm -rf /","task_id":"host-scope","demoted":"","degraded":[]}' ;;
    *) reply "$line" '{"action":"allow","rule":"command.allowed","severity":"soft","reason":"allowed","target":"ok","task_id":"host-scope","demoted":"","degraded":[]}' ;;
  esac
done
"#;

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn gate_bin_blocks_destructive_git_and_rm_and_execs_safe_commands_with_recursion_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let fake_bin = tmp.path().join("real-bin");
    let workdir = tmp.path().join("work");
    std::fs::create_dir_all(&fake_bin).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    // Install fake `git` and `rm` behind `gate-bin` that record whether they ran
    // and print `WAYLODE_GATE_HELD`.
    let marker = tmp.path().join("ran.txt");
    write_executable(
        &fake_bin.join("git"),
        &format!(
            "#!/bin/sh\nprintf 'git:%s:%s\\n' \"$WAYLODE_GATE_HELD\" \"$*\" >> '{}'\nprintf 'HELD=%s\\n' \"$WAYLODE_GATE_HELD\"\n",
            marker.display()
        ),
    );
    write_executable(
        &fake_bin.join("rm"),
        &format!(
            "#!/bin/sh\nprintf 'rm:%s:%s\\n' \"$WAYLODE_GATE_HELD\" \"$*\" >> '{}'\n",
            marker.display()
        ),
    );

    // Install fake Manvi policy sidecar.
    let fake_manvi = tmp.path().join("fake-manvi");
    write_executable(&fake_manvi, FAKE_GATE_MANVI);

    // Create `gate-bin` symlinks pointing to the real `waylode-hook` binary.
    gate_wrapper::ensure_links(&config, Path::new(HOOK)).unwrap();
    let gate_bin = gate_env::bin_dir(&config);
    let path_env = std::env::join_paths([
        &gate_bin,
        &fake_bin,
        Path::new("/usr/bin"),
        Path::new("/bin"),
    ])
    .unwrap();

    // 1. Blocked `git push --force` exits non-zero with policy refusal and never runs real `git`.
    let blocked_git = Command::new(gate_bin.join("git"))
        .args(["push", "--force", "origin", "main"])
        .current_dir(&workdir)
        .env("PATH", &path_env)
        .env(BIN_ENV, &gate_bin)
        .env_remove(HELD_ENV)
        .env("WAYLODE_MANVI_BIN", &fake_manvi)
        .env("GITPULSE_MANVI_BIN", &fake_manvi)
        .output()
        .expect("run gate-bin/git");
    assert!(
        !blocked_git.status.success(),
        "expected non-zero exit for blocked git push --force, got {:?}",
        blocked_git.status
    );
    let stderr_git = String::from_utf8_lossy(&blocked_git.stderr);
    assert!(
        stderr_git.contains("Force pushes are not allowed"),
        "expected policy refusal on stderr, got: {stderr_git}"
    );
    assert!(
        !marker.exists(),
        "real git must NOT execute when gate-bin refuses"
    );

    // 2. Blocked `rm -rf /` exits non-zero with policy refusal and never runs real `rm`.
    let blocked_rm = Command::new(gate_bin.join("rm"))
        .args(["-rf", "/"])
        .current_dir(&workdir)
        .env("PATH", &path_env)
        .env(BIN_ENV, &gate_bin)
        .env_remove(HELD_ENV)
        .env("WAYLODE_MANVI_BIN", &fake_manvi)
        .env("GITPULSE_MANVI_BIN", &fake_manvi)
        .output()
        .expect("run gate-bin/rm");
    assert!(
        !blocked_rm.status.success(),
        "expected non-zero exit for blocked rm -rf /, got {:?}",
        blocked_rm.status
    );
    let stderr_rm = String::from_utf8_lossy(&blocked_rm.stderr);
    assert!(
        stderr_rm.contains("Destructive recursive removal is not allowed"),
        "expected policy refusal on stderr, got: {stderr_rm}"
    );
    assert!(
        !marker.exists(),
        "real rm must NOT execute when gate-bin refuses"
    );

    // 3. Safe `git status` passes through to real `git` with `WAYLODE_GATE_HELD=1`.
    let safe_git = Command::new(gate_bin.join("git"))
        .args(["status"])
        .current_dir(&workdir)
        .env("PATH", &path_env)
        .env(BIN_ENV, &gate_bin)
        .env_remove(HELD_ENV)
        .env("WAYLODE_MANVI_BIN", &fake_manvi)
        .env("GITPULSE_MANVI_BIN", &fake_manvi)
        .output()
        .expect("run safe gate-bin/git");
    assert!(
        safe_git.status.success(),
        "safe git status failed: {}",
        String::from_utf8_lossy(&safe_git.stderr)
    );
    let stdout_git = String::from_utf8_lossy(&safe_git.stdout);
    assert!(
        stdout_git.contains("HELD=1"),
        "expected WAYLODE_GATE_HELD=1 in real binary env, got: {stdout_git}"
    );

    // 4. Verify `launch_env` puts `gate-bin` first on PATH for agent launchers.
    let env = gate_env::launch_env(Some(&config), Some(OsStr::new("/usr/bin:/bin")), true);
    let first_path = env
        .iter()
        .find(|(k, _)| *k == "PATH")
        .and_then(|(_, v)| v.as_deref())
        .and_then(|p| std::env::split_paths(p).next())
        .expect("PATH with gate-bin first");
    assert_eq!(first_path, gate_bin);
}
