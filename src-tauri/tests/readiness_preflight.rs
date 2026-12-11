//! Integration tests for the unified readiness preflight service and shared
//! doctor engine. Compiles and runs under `--no-default-features` as well as
//! the full desktop build.

use waylode_lib::doctor::{build_doctor_report, inspect_and_fix_mcp_configs, REQUIRED_BINARIES};
use waylode_lib::engine::git_cli::{git_preflight, GitPreflightStatus};
use waylode_lib::readiness::{
    classify_gh_auth_status, classify_ssh_readiness, collect_readiness, detect_ssh_key_filenames,
    ReadinessStatus,
};

#[test]
fn readiness_report_matches_shared_doctor_engine() {
    let report = collect_readiness(None);
    let direct_doctor = build_doctor_report(false);

    let report_bins: Vec<&str> = report
        .doctor
        .binaries
        .iter()
        .map(|b| b.id.as_str())
        .collect();
    let direct_bins: Vec<&str> = direct_doctor
        .binaries
        .iter()
        .map(|b| b.id.as_str())
        .collect();
    assert_eq!(report_bins, direct_bins);
    for required in REQUIRED_BINARIES {
        assert!(report_bins.contains(&required), "missing {required}");
    }
    assert_eq!(report.doctor.sandbox.backend, direct_doctor.sandbox.backend);
    assert_eq!(
        report.doctor.sandbox.available,
        direct_doctor.sandbox.available
    );
    assert_eq!(
        report.doctor.mcp_duplicates.len(),
        direct_doctor.mcp_duplicates.len()
    );
}

#[test]
fn git_preflight_on_this_machine_reports_clone_and_submodule_readiness() {
    let preflight = git_preflight();
    assert_eq!(preflight.status, GitPreflightStatus::Ok, "{preflight:?}");
    assert!(preflight
        .version
        .as_deref()
        .is_some_and(|v| v.starts_with("git version ")));
    // On this sandbox (git 2.56.1), both clone and submodule readiness are true.
    assert!(preflight.clone_ready);
    assert!(preflight.clone_warning.is_none());
    assert!(preflight.submodule_ready);
    assert!(preflight.submodule_warning.is_none());
}

#[test]
fn gh_and_ssh_readiness_never_leak_tokens_or_private_key_bytes() {
    let fake_token = "gho_SECRET_TOKEN_DO_NOT_LEAK_987654321";
    let gh_out = format!(
        "github.com\n  ✓ Logged in to github.com account devuser (keyring)\n  - Token: {fake_token}\n"
    );
    let gh = classify_gh_auth_status(true, true, &gh_out);
    assert_eq!(gh.status, ReadinessStatus::Ok);
    assert!(gh.detail.contains("devuser@github.com"));
    let gh_json = serde_json::to_string(&gh).expect("serialize gh");
    assert!(!gh_json.contains(fake_token));

    let dir = tempfile::tempdir().unwrap();
    let private_secret = "-----BEGIN OPENSSH PRIVATE KEY-----\nSUPER_SECRET_KEY_BYTES_XYZ\n";
    std::fs::write(dir.path().join("id_ed25519"), private_secret).unwrap();
    let keys = detect_ssh_key_filenames(dir.path());
    assert_eq!(keys, vec!["id_ed25519"]);
    let ssh = classify_ssh_readiness(false, 0, keys, false);
    assert_eq!(ssh.status, ReadinessStatus::Ok);
    let ssh_json = serde_json::to_string(&ssh).expect("serialize ssh");
    assert!(!ssh_json.contains("SUPER_SECRET_KEY_BYTES_XYZ"));
    assert!(!ssh_json.contains("BEGIN OPENSSH PRIVATE KEY"));
}

#[test]
fn shared_doctor_detects_and_fixes_duplicate_mcp_configs() {
    let home = tempfile::tempdir().unwrap();
    let cursor_dir = home.path().join(".cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_json = cursor_dir.join("mcp.json");
    std::fs::write(
        &cursor_json,
        r#"{
  "mcpServers": {
    "devmap": { "command": "/usr/local/bin/devmap", "args": ["mcp"] },
    "waylode": { "command": "/usr/local/bin/waylode-mcp", "args": [] }
  }
}"#,
    )
    .unwrap();

    let before = inspect_and_fix_mcp_configs(home.path(), true, false);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].status, "missing_env");

    let fixed = inspect_and_fix_mcp_configs(home.path(), true, true);
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0].status, "fixed");

    let after = inspect_and_fix_mcp_configs(home.path(), true, false);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].status, "ok");
}
