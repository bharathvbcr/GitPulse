//! Headless integration tests for bounded agent_connect verification probes
//! (login-shell PATH probe, `waylode-mcp` stdio `initialize` health probe, and
//! dock launcher CLI availability).

use std::time::{Duration, Instant};
use waylode_lib::agent_connect::{
    probe_agent_cli_availability_with, probe_login_shell_path_with, probe_mcp_health_with_deadline,
    McpHealthStatus, PathProbeStatus,
};

#[cfg(unix)]
#[test]
fn real_waylode_mcp_binary_passes_bounded_health_probe() {
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_waylode-mcp"));
    let started = Instant::now();
    let res = probe_mcp_health_with_deadline(&bin, Duration::from_secs(3));
    let elapsed = started.elapsed();
    assert_eq!(
        res.status,
        McpHealthStatus::Ok,
        "health probe failed: {res:?}"
    );
    assert!(res.protocol_version.is_some(), "{res:?}");
    assert!(res.server_name.is_some(), "{res:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "probe should finish well within 3s, took {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn hanging_mcp_probe_times_out_cleanly_within_budget() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("hang-mcp");
    std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let started = Instant::now();
    let res = probe_mcp_health_with_deadline(&script, Duration::from_millis(300));
    let elapsed = started.elapsed();
    assert_eq!(res.status, McpHealthStatus::Timeout, "{res:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout probe exceeded 3s budget: {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn login_shell_path_probe_detects_missing_and_ok_without_editing_profiles() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let local_bin = home.join(".local/bin");
    let cargo_bin = home.join(".cargo/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&cargo_bin).unwrap();

    let fake_shell_missing = dir.path().join("fake-zsh-missing");
    std::fs::write(&fake_shell_missing, "#!/bin/sh\nprintf '/usr/bin:/bin'\n").unwrap();
    std::fs::set_permissions(&fake_shell_missing, std::fs::Permissions::from_mode(0o755)).unwrap();

    let missing = probe_login_shell_path_with(
        fake_shell_missing.to_str().unwrap(),
        &home,
        &cargo_bin,
        None,
        None,
        Duration::from_secs(3),
    );
    assert_eq!(missing.status, PathProbeStatus::Missing, "{missing:?}");
    assert!(!missing.local_bin_on_path);
    assert!(!missing.remediation_commands.is_empty());

    let fake_shell_ok = dir.path().join("fake-sh-ok");
    std::fs::write(
        &fake_shell_ok,
        format!("#!/bin/sh\nprintf '{}:/usr/bin'\n", local_bin.display()),
    )
    .unwrap();
    std::fs::set_permissions(&fake_shell_ok, std::fs::Permissions::from_mode(0o755)).unwrap();

    let ok = probe_login_shell_path_with(
        fake_shell_ok.to_str().unwrap(),
        &home,
        &cargo_bin,
        None,
        None,
        Duration::from_secs(3),
    );
    assert_eq!(ok.status, PathProbeStatus::Ok, "{ok:?}");
    assert!(ok.local_bin_on_path);
    assert!(ok.remediation_commands.is_empty());

    // Never edits shell profiles automatically.
    assert!(!home.join(".zshrc").exists());
    assert!(!home.join(".bashrc").exists());
    assert!(!home.join(".profile").exists());
}

#[test]
fn cli_availability_distinguishes_installed_and_missing_launchers() {
    let finder = |name: &str| match name {
        "claude" => Some("/usr/local/bin/claude".to_string()),
        "manvi" => Some("/usr/local/bin/manvi".to_string()),
        _ => None,
    };
    let availability = probe_agent_cli_availability_with(&finder);
    assert!(!availability.timed_out);
    assert_eq!(availability.launchers.len(), 5);
    assert!(
        availability
            .launchers
            .iter()
            .find(|l| l.kind == "claude")
            .unwrap()
            .installed
    );
    assert!(
        !availability
            .launchers
            .iter()
            .find(|l| l.kind == "codex")
            .unwrap()
            .installed
    );
    assert!(
        availability
            .launchers
            .iter()
            .find(|l| l.kind == "manvi")
            .unwrap()
            .installed
    );
}
