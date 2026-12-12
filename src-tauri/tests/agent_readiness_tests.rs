//! Integration tests for the unified Agent Readiness service:
//! - Login-shell PATH reachability and `~/.cargo/bin` shadowing detection
//! - Bounded `waylode-mcp` stdio `initialize` handshake verification
//! - Real child-process timeout enforcement (< 3s) and clean termination
//! - Cached snapshot state updates

use std::path::Path;
use std::time::Duration;
use waylode_lib::agent_readiness::{
    probe_shell_path_with, probe_waylode_mcp_with, AgentReadinessState, BoundedProbeRunner,
    ProbeRun, ProbeRunner, ProbeStatus, PROBE_OUTPUT_CAP,
};

struct StubProbeRunner {
    path_result: Result<ProbeRun, String>,
    mcp_result: Result<ProbeRun, String>,
}

impl ProbeRunner for StubProbeRunner {
    fn run_probe(
        &self,
        _program: &str,
        _args: &[String],
        stdin: Option<&[u8]>,
        _deadline: Duration,
        _cap: usize,
    ) -> Result<ProbeRun, String> {
        if stdin.is_some() {
            self.mcp_result.clone()
        } else {
            self.path_result.clone()
        }
    }
}

fn valid_mcp_response() -> ProbeRun {
    ProbeRun {
        success: true,
        stdout: r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"waylode-mcp","version":"0.2.0"}}}"#.into(),
        stderr: String::new(),
        timed_out: false,
    }
}

#[test]
fn path_probe_passes_when_local_bin_is_on_path_without_shadowing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let local_bin = home.join(".local/bin");
    let cargo_bin = home.join(".cargo/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    let runner = StubProbeRunner {
        path_result: Ok(ProbeRun {
            success: true,
            stdout: format!("{}:/usr/bin:/bin", local_bin.display()),
            stderr: String::new(),
            timed_out: false,
        }),
        mcp_result: Ok(valid_mcp_response()),
    };

    let res = probe_shell_path_with(&home, &cargo_bin, Some("/bin/zsh"), None, None, &runner);
    assert_eq!(res.status, ProbeStatus::Pass);
    assert_eq!(res.local_bin_on_path, Some(true));
    assert!(res.shadowing_binaries.is_empty());
    assert!(res.remediation_commands.is_empty());
}

#[test]
fn path_probe_warns_with_copyable_shell_line_without_editing_dotfiles() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cargo_bin = home.join(".cargo/bin");
    std::fs::create_dir_all(&home).unwrap();
    let runner = StubProbeRunner {
        path_result: Ok(ProbeRun {
            success: true,
            stdout: "/usr/local/bin:/usr/bin:/bin".into(),
            stderr: String::new(),
            timed_out: false,
        }),
        mcp_result: Ok(valid_mcp_response()),
    };

    let res = probe_shell_path_with(&home, &cargo_bin, Some("/bin/zsh"), None, None, &runner);
    assert_eq!(res.status, ProbeStatus::Warn);
    assert_eq!(res.local_bin_on_path, Some(false));
    assert!(res
        .remediation_commands
        .iter()
        .any(|c| c.contains(r#"export PATH="$HOME/.local/bin:$PATH""#)));
    // Must never create or edit user shell profile dotfiles.
    assert!(!home.join(".zshrc").exists());
    assert!(!home.join(".bashrc").exists());
    assert!(!home.join(".profile").exists());
}

#[test]
fn path_probe_detects_shadowing_copies_in_cargo_bin() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let local_bin = home.join(".local/bin");
    let cargo_bin = home.join(".cargo/bin");
    let bundle = dir.path().join("bundle");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&cargo_bin).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    let mcp = bundle.join("waylode-mcp");
    std::fs::write(&mcp, b"bundled").unwrap();
    std::fs::write(cargo_bin.join("waylode-mcp"), b"older").unwrap();

    let runner = StubProbeRunner {
        path_result: Ok(ProbeRun {
            success: true,
            stdout: format!("{}:{}:/usr/bin", cargo_bin.display(), local_bin.display()),
            stderr: String::new(),
            timed_out: false,
        }),
        mcp_result: Ok(valid_mcp_response()),
    };

    let res = probe_shell_path_with(
        &home,
        &cargo_bin,
        Some("/bin/bash"),
        Some(&mcp),
        None,
        &runner,
    );
    assert_eq!(res.status, ProbeStatus::Warn);
    assert_eq!(res.shadowing_binaries.len(), 1);
    assert!(res
        .remediation_commands
        .iter()
        .any(|c| c == "cargo uninstall waylode"));
}

#[test]
fn mcp_probe_validates_initialize_response_and_handles_timeouts() {
    let pass_runner = StubProbeRunner {
        path_result: Ok(ProbeRun {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        }),
        mcp_result: Ok(valid_mcp_response()),
    };
    let pass = probe_waylode_mcp_with(Some(Path::new("/app/waylode-mcp")), &pass_runner);
    assert_eq!(pass.status, ProbeStatus::Pass);
    assert!(pass.detail.contains("waylode-mcp 0.2.0"));

    let timeout_runner = StubProbeRunner {
        path_result: Ok(ProbeRun {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        }),
        mcp_result: Ok(ProbeRun {
            success: false,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        }),
    };
    let timeout = probe_waylode_mcp_with(Some(Path::new("/app/waylode-mcp")), &timeout_runner);
    assert_eq!(timeout.status, ProbeStatus::Error);
    assert!(timeout.summary.contains("timed out"));
    assert!(!timeout.remediation_commands.is_empty());
}

#[cfg(unix)]
#[test]
fn bounded_probe_runner_terminates_hanging_child_within_budget() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("hang-mcp.sh");
    std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let runner = BoundedProbeRunner;
    let start = std::time::Instant::now();
    let run = runner
        .run_probe(
            &script.to_string_lossy(),
            &[],
            Some(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n"),
            Duration::from_millis(250),
            PROBE_OUTPUT_CAP,
        )
        .expect("bounded probe should report timeout cleanly");
    assert!(run.timed_out, "hanging child must be reported as timed_out");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "bounded probe must terminate child well within 3s"
    );
}

#[test]
fn readiness_state_caches_latest_snapshot() {
    let state = AgentReadinessState::default();
    assert!(state.cached().is_none());
    let snap = waylode_lib::agent_readiness::probe_for_this_app(None);
    let updated = state.update(snap.clone());
    assert_eq!(state.cached(), Some(updated));
}
