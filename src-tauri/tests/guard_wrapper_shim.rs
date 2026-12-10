//! Integration tests for the cross-vendor PATH command shim (`guard-bin`) and
//! `waylode-hook command-gate --argv`.

#![cfg(unix)]

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use waylode_lib::engine::agent_bus::{
    default_capabilities_for_peer, PeerRecord, GATING_LABEL_SHIM_GATED,
};
use waylode_lib::hooks::guard_wrapper::{
    classify_gate_output, ensure_guard_links, guard_bin_dir, guard_launch_env, guard_links_problem,
    invocation, reconstruct_command_line, strip_guard_bin_from_path, GuardOutcome, EXIT_DENIED,
    GUARD_BIN_ENV, GUARD_HELD_ENV, GUARD_PROGRAMS,
};
use waylode_lib::hooks::lease_wrapper::resolve_program;
use waylode_lib::hooks::{HookOutput, PermissionDecision, PRE_TOOL_USE};
use waylode_lib::procguard::LockedSpawn;

fn os(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

fn hook_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_waylode-hook"))
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn guard_bin_symlinks_resolve_real_binary_and_keep_lease_bin_isolated() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = root.join("config");
    let real_bin = root.join("real-bin");
    std::fs::create_dir_all(&real_bin).unwrap();

    let hook = hook_bin();
    ensure_guard_links(&config, &hook).unwrap();

    let gbin = guard_bin_dir(&config);
    assert_ne!(gbin, waylode_lib::sysload::lease::bin_dir(&config));
    assert_eq!(guard_links_problem(&gbin, Some(&hook)), None);
    for prog in GUARD_PROGRAMS {
        assert_eq!(std::fs::read_link(gbin.join(prog)).unwrap(), hook);
        assert_eq!(
            invocation(&os(&[prog, "--help"])),
            Some((prog.to_string(), os(&["--help"])))
        );
    }

    let real_git = real_bin.join("git");
    write_exec(&real_git, "#!/bin/sh\necho real-git\n");

    let combined_path = std::env::join_paths([&gbin, &real_bin]).unwrap();
    let stripped = strip_guard_bin_from_path(&combined_path, std::slice::from_ref(&gbin));
    assert_eq!(
        resolve_program("git", &stripped, std::slice::from_ref(&gbin), &hook),
        Some(real_git)
    );

    let launch_env = guard_launch_env(Some(&config), Some(OsStr::new("/usr/bin:/bin")), true);
    let path_entry = launch_env
        .iter()
        .find(|(k, _)| *k == "PATH")
        .and_then(|(_, v)| v.as_ref())
        .expect("PATH must be updated when guard-bin is enabled");
    let first = std::env::split_paths(path_entry).next().unwrap();
    assert_eq!(first, gbin);
    assert!(launch_env
        .iter()
        .any(|(k, v)| *k == GUARD_BIN_ENV && v.as_deref() == Some(gbin.as_os_str())));
    assert!(launch_env
        .iter()
        .any(|(k, v)| *k == GUARD_HELD_ENV && v.is_none()));
}

#[test]
fn guard_bin_execs_allowed_commands_and_prevents_recursion() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = root.join("config");
    let real_bin = root.join("real-bin");
    std::fs::create_dir_all(&real_bin).unwrap();

    let hook = hook_bin();
    ensure_guard_links(&config, &hook).unwrap();
    let gbin = guard_bin_dir(&config);

    write_exec(
        &real_bin.join("git"),
        "#!/bin/sh\nprintf 'args=%s held=%s\\n' \"$*\" \"${WAYLODE_GUARD_HELD:-unset}\"\nexit 7\n",
    );
    write_exec(
        &real_bin.join("kill"),
        "#!/bin/sh\nprintf 'kill=%s\\n' \"$*\"\nexit 0\n",
    );

    let path = std::env::join_paths([&gbin, &real_bin, &PathBuf::from("/usr/bin")]).unwrap();

    // Allowed `git status` preserves args, stdout, exit code, and sets recursion marker.
    let out = Command::new(gbin.join("git"))
        .args(["status", "--short"])
        .env("PATH", &path)
        .env(GUARD_BIN_ENV, &gbin)
        .env_remove(GUARD_HELD_ENV)
        .output_locked()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "args=status --short held=1"
    );

    // Allowed single-PID `kill 999999` execs cleanly.
    let kill_out = Command::new(gbin.join("kill"))
        .arg("999999")
        .env("PATH", &path)
        .env(GUARD_BIN_ENV, &gbin)
        .env_remove(GUARD_HELD_ENV)
        .output_locked()
        .unwrap();
    assert_eq!(kill_out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&kill_out.stdout).trim(),
        "kill=999999"
    );

    // Recursion marker bypasses gating cleanly with zero stderr noise.
    let rec = Command::new(gbin.join("git"))
        .args(["update-ref", "-d", "refs/gitpulse/test"])
        .env("PATH", &path)
        .env(GUARD_BIN_ENV, &gbin)
        .env(GUARD_HELD_ENV, "1")
        .output_locked()
        .unwrap();
    assert_eq!(rec.status.code(), Some(7));
    assert!(
        rec.stderr.is_empty(),
        "recursion pass-through must not emit gate stderr: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
}

#[test]
fn guard_bin_and_explicit_argv_mode_block_denied_git_and_pkill_with_exit_126() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = root.join("config");
    let real_bin = root.join("real-bin");
    std::fs::create_dir_all(&real_bin).unwrap();

    let hook = hook_bin();
    ensure_guard_links(&config, &hook).unwrap();
    let gbin = guard_bin_dir(&config);

    write_exec(&real_bin.join("git"), "#!/bin/sh\necho SHOULD_NOT_RUN\n");
    write_exec(&real_bin.join("pkill"), "#!/bin/sh\necho SHOULD_NOT_RUN\n");

    let path = std::env::join_paths([&gbin, &real_bin, &PathBuf::from("/usr/bin")]).unwrap();

    // 1. Blocked git ref mutation via `guard-bin/git`
    let git_out = Command::new(gbin.join("git"))
        .args(["update-ref", "-d", "refs/gitpulse/test"])
        .env("PATH", &path)
        .env(GUARD_BIN_ENV, &gbin)
        .env_remove(GUARD_HELD_ENV)
        .output_locked()
        .unwrap();
    assert_eq!(git_out.status.code(), Some(EXIT_DENIED));
    assert!(git_out.stdout.is_empty(), "real git must never run");
    let git_err = String::from_utf8_lossy(&git_out.stderr);
    assert!(
        git_err.contains("waylode command-gate denied:"),
        "expected denial on stderr, got: {git_err}"
    );

    // 2. Blocked pkill targeting a live dummy `claude` process via `command-gate --argv`
    let dummy_claude = root.join("claude");
    std::fs::copy("/bin/sleep", &dummy_claude).unwrap();
    std::fs::set_permissions(&dummy_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(&dummy_claude)
        .arg("60")
        .spawn_locked()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));

    let pkill_out = Command::new(&hook)
        .args(["command-gate", "--argv", "--", "pkill", "-f", "claude"])
        .env("PATH", &path)
        .env(GUARD_BIN_ENV, &gbin)
        .env_remove(GUARD_HELD_ENV)
        .output_locked()
        .unwrap();

    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(pkill_out.status.code(), Some(EXIT_DENIED));
    assert!(pkill_out.stdout.is_empty(), "real pkill must never run");
    let pkill_err = String::from_utf8_lossy(&pkill_out.stderr);
    assert!(
        pkill_err.contains("waylode command-gate denied:"),
        "expected Signal Guard denial on stderr, got: {pkill_err}"
    );
}

#[test]
fn reconstruct_classify_and_capabilities_distinguish_shim_gated_from_hook_gated() {
    assert_eq!(
        reconstruct_command_line("pkill", &os(&["-f", "sleep 60", "-u", "alice"])),
        "pkill -f 'sleep 60' -u alice"
    );
    assert_eq!(
        classify_gate_output(HookOutput::notice("harness unreachable")),
        GuardOutcome::Allow {
            warning: Some("harness unreachable".into()),
        }
    );
    assert_eq!(
        classify_gate_output(HookOutput {
            hook_specific_output: Some(waylode_lib::hooks::HookSpecificOutput {
                hook_event_name: PRE_TOOL_USE.into(),
                permission_decision: Some(PermissionDecision::Deny),
                permission_decision_reason: Some("denied by Manvi".into()),
                additional_context: None,
            }),
            system_message: None,
        }),
        GuardOutcome::Deny("denied by Manvi".into())
    );

    let make_peer = |provider: &str, surface: &str, term_id: Option<&str>| PeerRecord {
        peer_id: format!("{provider}:test"),
        provider: provider.to_string(),
        surface: surface.to_string(),
        provider_session_id: None,
        terminal_session_id: term_id.map(str::to_string),
        run_id: None,
        worktree_path: "/tmp/repo".to_string(),
        branch: None,
        role: None,
        turn_state: "idle".to_string(),
        auto_wake: false,
        pid: None,
        proc_start_ns: None,
        proc_identity: None,
        transcript_path: None,
        skills: Vec::new(),
        status_note: None,
        model: None,
        availability: None,
        current_task_id: None,
        current_task_summary: None,
        workspace_paths: Vec::new(),
        artifact_dir: None,
        updated_at_ms: 0,
        capabilities: None,
    };

    let claude = default_capabilities_for_peer(&make_peer("claude", "terminal", Some("t-1")));
    assert_eq!(claude.gating_label.as_deref(), Some("hook_gated"));
    assert!(!claude.ungated);

    for provider in ["codex", "agy", "grok"] {
        let pty = default_capabilities_for_peer(&make_peer(provider, "terminal", Some("t-2")));
        assert_eq!(pty.gating_label.as_deref(), Some(GATING_LABEL_SHIM_GATED));
        assert!(!pty.ungated);

        let external = default_capabilities_for_peer(&make_peer(provider, "external_cli", None));
        assert_eq!(external.gating_label.as_deref(), Some("ungated"));
        assert!(external.ungated);
    }

    let agy_ide = default_capabilities_for_peer(&make_peer("agy", "ide", None));
    assert_eq!(agy_ide.gating_label.as_deref(), Some("ungated"));
    assert!(agy_ide.ungated);
}
