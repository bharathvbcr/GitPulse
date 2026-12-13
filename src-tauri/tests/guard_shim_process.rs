//! Process-boundary integration tests for the host-agnostic PATH command-guard
//! shim (`waylode-hook guard-shim` and `<config>/guard-bin` symlinks).

#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

use waylode_lib::hooks::guard_shim::{
    bin_dir, ensure_links, BIN_ENV, EXIT_DENIED, HELD_ENV, PROGRAMS,
};

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

struct ShimFixture {
    _dir: tempfile::TempDir,
    config: PathBuf,
    guard_bin: PathBuf,
    real_bin: PathBuf,
    marker: PathBuf,
    /// Where the hook under test logs (`logging::LOG_DIR_ENV`), so it never
    /// writes into the user's real log.
    logs: PathBuf,
}

impl ShimFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let real_bin = dir.path().join("real-bin");
        let marker = dir.path().join("real-ran.txt");
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&real_bin).unwrap();
        std::fs::create_dir_all(&logs).unwrap();

        ensure_links(&config, Path::new(HOOK)).expect("ensure_links against compiled waylode-hook");
        let guard_bin = bin_dir(&config);

        // Fake real binaries that record invocation, WAYLODE_GUARD_HELD, and PATH.
        for prog in PROGRAMS {
            let script = format!(
                "#!/bin/sh\nprintf 'prog={prog} held=%s path=%s args=%s\\n' \"$WAYLODE_GUARD_HELD\" \"$PATH\" \"$*\" > \"{}\"\nexit ${{FAKE_EXIT_CODE:-0}}\n",
                marker.display()
            );
            write_exec(&real_bin.join(prog), &script);
        }

        Self {
            _dir: dir,
            config,
            guard_bin,
            real_bin,
            marker,
            logs,
        }
    }

    fn shimmed_path(&self) -> std::ffi::OsString {
        std::env::join_paths([&self.guard_bin, &self.real_bin]).unwrap()
    }
}

#[test]
fn version_advertises_guard_shim_and_ensure_links_populates_guard_bin() {
    let logs = tempfile::tempdir().unwrap();
    let out = Command::new(HOOK)
        .arg("--version")
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .output_locked()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("guard-shim"),
        "waylode-hook --version must advertise guard-shim: {stdout}"
    );

    let fx = ShimFixture::new();
    for prog in PROGRAMS {
        let link = fx.guard_bin.join(prog);
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new(HOOK));
    }
}

#[test]
fn permitted_git_command_execs_real_binary_with_reentry_guard_and_stripped_path() {
    let fx = ShimFixture::new();
    let out = Command::new(fx.guard_bin.join("git"))
        .args(["status", "--short"])
        .env_clear()
        .env("HOME", fx.config.parent().unwrap())
        .env(waylode_lib::logging::LOG_DIR_ENV, &fx.logs)
        .env("PATH", fx.shimmed_path())
        .env(BIN_ENV, &fx.guard_bin)
        .env("WAYLODE_TERMINAL_SESSION", "term-test-1")
        .env("FAKE_EXIT_CODE", "7")
        .output_locked()
        .unwrap();

    // Exit code from real binary is preserved verbatim.
    assert_eq!(out.status.code(), Some(7));

    // Real binary actually executed, saw WAYLODE_GUARD_HELD=1, and did NOT see guard-bin on PATH.
    let recorded = std::fs::read_to_string(&fx.marker).expect("real git should have run");
    assert!(recorded.contains("prog=git"), "{recorded}");
    assert!(recorded.contains("held=1"), "{recorded}");
    assert!(
        !recorded.contains(&fx.guard_bin.display().to_string()),
        "guard-bin must be stripped from child PATH: {recorded}"
    );
    assert!(recorded.contains("args=status --short"), "{recorded}");

    // Fail-loud invariant: without Manvi installed on this isolated PATH, stderr
    // explicitly states that the command ran ungated rather than staying silent.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("guard-shim"),
        "expected explicit fail-loud notice on stderr when harness is unavailable, got: {stderr}"
    );
}

#[test]
fn reentry_guard_bypasses_policy_and_execs_real_binary() {
    let fx = ShimFixture::new();
    let out = Command::new(fx.guard_bin.join("pkill"))
        .args(["-f", ".*"])
        .env_clear()
        .env("HOME", fx.config.parent().unwrap())
        .env(waylode_lib::logging::LOG_DIR_ENV, &fx.logs)
        .env("PATH", fx.shimmed_path())
        .env(BIN_ENV, &fx.guard_bin)
        .env("WAYLODE_TERMINAL_SESSION", "term-test-2")
        .env(HELD_ENV, "1")
        .output_locked()
        .unwrap();

    assert!(out.status.success(), "re-entry should bypass policy");
    let recorded = std::fs::read_to_string(&fx.marker).expect("real pkill should have run");
    assert!(recorded.contains("prog=pkill"), "{recorded}");
    assert!(recorded.contains("held=1"), "{recorded}");
    assert!(
        out.stderr.is_empty(),
        "re-entry bypass should not emit policy noise: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn standalone_terminal_without_waylode_env_bypasses_shim_transparently() {
    let fx = ShimFixture::new();
    let out = Command::new(fx.guard_bin.join("pkill"))
        .args(["-f", ".*"])
        .env_clear()
        .env("HOME", fx.config.parent().unwrap())
        .env(waylode_lib::logging::LOG_DIR_ENV, &fx.logs)
        .env("PATH", fx.shimmed_path())
        .output_locked()
        .unwrap();

    assert!(
        out.status.success(),
        "standalone terminal without Waylode env should pass straight through"
    );
    let recorded = std::fs::read_to_string(&fx.marker).expect("real pkill should have run");
    assert!(recorded.contains("prog=pkill"), "{recorded}");
    assert!(
        out.stderr.is_empty(),
        "standalone terminal should see zero stderr noise: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn signal_guard_blocks_dangerous_pkill_before_real_binary_executes() {
    let fx = ShimFixture::new();

    // Spawn a harmless decoy process named `gitpulse` with a unique token in
    // argv so Signal Guard's `is_gitpulse` check deterministically refuses
    // `pkill -f` matching it, even in a minimal container with few processes.
    let decoy_bin = fx._dir.path().join("gitpulse");
    write_exec(&decoy_bin, "#!/bin/sh\nsleep 30\n");
    let mut decoy = Command::new(&decoy_bin)
        .arg("guard-shim-decoy-token")
        .spawn_locked()
        .expect("spawn decoy waylode process");

    // Give the kernel a brief moment to register the process argv.
    std::thread::sleep(std::time::Duration::from_millis(50));

    let out = Command::new(fx.guard_bin.join("pkill"))
        .args(["-f", "guard-shim-decoy-token"])
        .env_clear()
        .env("HOME", fx.config.parent().unwrap())
        .env(waylode_lib::logging::LOG_DIR_ENV, &fx.logs)
        .env("PATH", fx.shimmed_path())
        .env(BIN_ENV, &fx.guard_bin)
        .env("WAYLODE_TERMINAL_SESSION", "term-test-3")
        .env("WAYLODE_AGENT_KIND", "grok")
        .output_locked()
        .unwrap();

    let _ = decoy.kill();
    let _ = decoy.wait();

    assert_eq!(
        out.status.code(),
        Some(EXIT_DENIED),
        "Signal Guard must refuse pkill targeting a Waylode process; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !fx.marker.exists(),
        "real pkill must NOT execute when Signal Guard denies"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("BLOCKED"),
        "stderr must print clear refusal: {stderr}"
    );
}

#[test]
fn pure_helpers_and_peer_capabilities_cover_all_guard_shim_contracts() {
    use std::ffi::{OsStr, OsString};
    use waylode_lib::engine::agent_bus::{default_capabilities_for_peer, PeerRecord};
    use waylode_lib::hooks::guard_shim::{
        evaluate_output, identity_serves_guard_shim, launch_env, parse_invocation,
        reconstruct_command, should_inject_guard_bin, strip_dirs_from_path, InvocationMode,
        ShimAction,
    };
    use waylode_lib::hooks::{HookOutput, HookSpecificOutput, PermissionDecision, PRE_TOOL_USE};

    // `hooks::decision` is private to the hooks module; build the same
    // permission verdict from the public fields.
    let decision = |event: &str, decision: PermissionDecision, reason: String| HookSpecificOutput {
        hook_event_name: event.to_string(),
        permission_decision: Some(decision),
        permission_decision_reason: Some(reason),
        additional_context: None,
    };

    let os = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();

    // Invocation parsing: symlinks + explicit subcommand + non-matches.
    for prog in PROGRAMS {
        let (p, a, m) = parse_invocation(&os(&[prog, "-v"])).unwrap();
        assert_eq!(
            (p.as_str(), a, m),
            (prog, os(&["-v"]), InvocationMode::Symlink)
        );
    }
    let (p, a, m) =
        parse_invocation(&os(&["waylode-hook", "guard-shim", "--", "git", "status"])).unwrap();
    assert_eq!(
        (p.as_str(), a, m),
        ("git", os(&["status"]), InvocationMode::Subcommand)
    );
    assert!(parse_invocation(&os(&["waylode-hook", "command-gate"])).is_none());
    assert!(parse_invocation(&os(&["cargo", "build"])).is_none());

    // Launcher selection: codex, agy, grok only.
    assert!(should_inject_guard_bin(Some("codex")));
    assert!(should_inject_guard_bin(Some("agy")));
    assert!(should_inject_guard_bin(Some("grok")));
    assert!(!should_inject_guard_bin(Some("claude")));
    assert!(!should_inject_guard_bin(Some("manvi")));
    assert!(!should_inject_guard_bin(None));

    // Command reconstruction with spaces, empty strings, and quotes.
    assert_eq!(
        reconstruct_command("pkill", &os(&["-f", "sleep 60", "-u", "alice"])),
        "pkill -f 'sleep 60' -u alice"
    );
    assert_eq!(
        reconstruct_command("rm", &os(&["", "it's; $HOME"])),
        "rm '' 'it'\\''s; $HOME'"
    );

    // Verdict evaluation: Deny, Ask (warning vs fail-closed), notice, clean allow.
    let deny = HookOutput {
        hook_specific_output: Some(decision(
            PRE_TOOL_USE,
            PermissionDecision::Deny,
            "blocked by signal guard".into(),
        )),
        system_message: None,
    };
    assert_eq!(
        evaluate_output(&deny, false),
        ShimAction::Deny {
            reason: "blocked by signal guard".into(),
            exit_code: EXIT_DENIED,
        }
    );

    let ask = HookOutput {
        hook_specific_output: Some(decision(
            PRE_TOOL_USE,
            PermissionDecision::Ask,
            "dynamic pattern".into(),
        )),
        system_message: None,
    };
    assert!(matches!(
        evaluate_output(&ask, false),
        ShimAction::AllowWithNotice(ref s) if s.contains("WARNING")
    ));
    assert!(matches!(
        evaluate_output(&ask, true),
        ShimAction::Deny { exit_code, .. } if exit_code == EXIT_DENIED
    ));
    assert!(matches!(
        evaluate_output(&HookOutput::notice("harness unavailable"), false),
        ShimAction::AllowWithNotice(ref s) if s.contains("harness unavailable")
    ));
    assert_eq!(
        evaluate_output(&HookOutput::silent(), false),
        ShimAction::Allow
    );

    // PATH stripping & identity validation.
    let g = PathBuf::from("/tmp/cfg/guard-bin");
    let u = PathBuf::from("/usr/bin");
    let joined = std::env::join_paths([&g, &u]).unwrap();
    assert_eq!(
        std::env::split_paths(&strip_dirs_from_path(&joined, std::slice::from_ref(&g)))
            .collect::<Vec<_>>(),
        vec![u]
    );
    assert!(identity_serves_guard_shim(
        "waylode-hook 0.2.0\nsubcommands: command-gate, lease, guard-shim\n"
    )
    .is_ok());
    assert!(identity_serves_guard_shim("waylode-hook 0.2.0\nsubcommands: lease\n").is_err());

    // launch_env injects guard-bin when enabled & valid, removes BIN_ENV when disabled.
    let fx = ShimFixture::new();
    let enabled = launch_env(Some(&fx.config), Some(OsStr::new("/usr/bin")), true);
    assert_eq!(enabled.len(), 2);
    assert_eq!(enabled[0].0, "PATH");
    assert_eq!(
        enabled[1],
        (BIN_ENV, Some(fx.guard_bin.clone().into_os_string()))
    );
    assert_eq!(
        launch_env(Some(&fx.config), Some(OsStr::new("/usr/bin")), false),
        vec![(BIN_ENV, None)]
    );

    // Peer capabilities distinguish shim_gated vs hook_gated vs ungated.
    let make_peer = |provider: &str, surface: &str, terminal_sid: Option<&str>| PeerRecord {
        peer_id: format!("{provider}:test"),
        provider: provider.to_string(),
        surface: surface.to_string(),
        provider_session_id: None,
        terminal_session_id: terminal_sid.map(str::to_string),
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
        updated_at_ms: 0,
        capabilities: None,
        model: None,
        availability: None,
        current_task_id: None,
        current_task_summary: None,
        workspace_paths: Vec::new(),
        artifact_dir: None,
    };
    assert_eq!(
        default_capabilities_for_peer(&make_peer("claude", "terminal", Some("t1")))
            .gating_label
            .as_deref(),
        Some("hook_gated")
    );
    // Codex started by Waylode gets PreToolUse hooks injected at launch, so
    // it reads hook_gated like Claude (the shim applies to it as well); see
    // `default_capabilities_distinguish_shim_gated_from_ungated_and_hook_gated`
    // in engine::agent_bus.
    let codex = default_capabilities_for_peer(&make_peer("codex", "terminal", Some("t2")));
    assert!(!codex.ungated);
    assert_eq!(codex.gating_label.as_deref(), Some("hook_gated"));
    for provider in ["agy", "grok"] {
        let caps = default_capabilities_for_peer(&make_peer(provider, "terminal", Some("t2")));
        assert!(!caps.ungated);
        assert_eq!(caps.gating_label.as_deref(), Some("shim_gated"));
    }
    let agy_ide = default_capabilities_for_peer(&make_peer("agy", "ide", None));
    assert!(agy_ide.ungated);
    assert_eq!(agy_ide.gating_label.as_deref(), Some("ungated"));

    // Cursor is gated wherever it runs, without the shim: its PreToolUse
    // guards are installed in cursor-hooks.json, so an IDE peer reads
    // hook_gated (the same expectation as engine::agent_bus's own test).
    let cursor_ide = default_capabilities_for_peer(&make_peer("cursor", "ide", None));
    assert!(!cursor_ide.ungated);
    assert_eq!(cursor_ide.gating_label.as_deref(), Some("hook_gated"));
}
