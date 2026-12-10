//! Integration tests for OS MDM-anchored organization policy bundles and the
//! local policy daemon (`wayloded --policy-daemon`).

use ed25519_dalek::SigningKey;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_lib::harness::policy::{HostScope, PolicyStatus};
use waylode_lib::policy_daemon::client;
use waylode_lib::policy_daemon::mdm::{
    load_mdm_artifacts_from_dir, PinnedOrgKeyEntry, PinnedOrgKeySet, ORG_POLICY_BUNDLE_FILE,
    PINNED_KEYS_FILE, REVOCATIONS_FILE,
};
use waylode_lib::policy_daemon::server::{merge_mdm_scope, PolicyDaemonConfig, PolicyEngine};
use waylode_lib::policy_daemon::state::AntiRollbackState;
use waylode_lib::remote::config::{OrgPolicyBundle, RemoteApprovalPolicy};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn make_keypair(seed: u8) -> (SigningKey, String) {
    let sk = SigningKey::from_bytes(&[seed; 32]);
    let pk_hex = sk
        .verifying_key()
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    (sk, pk_hex)
}

fn write_pinned_keys(dir: &Path, keys: &[(&str, &str)]) {
    let entries: Vec<serde_json::Value> = keys
        .iter()
        .map(|(id, pk)| serde_json::json!({ "key_id": id, "public_key": pk }))
        .collect();
    let payload = serde_json::json!({ "keys": entries });
    std::fs::write(
        dir.join(PINNED_KEYS_FILE),
        serde_json::to_vec_pretty(&payload).unwrap(),
    )
    .unwrap();
}

fn write_bundle(dir: &Path, bundle: &OrgPolicyBundle) {
    std::fs::write(
        dir.join(ORG_POLICY_BUNDLE_FILE),
        serde_json::to_vec_pretty(bundle).unwrap(),
    )
    .unwrap();
}

#[test]
fn org_policy_bundle_signs_verifies_and_detects_agent_policy_tampering() {
    let (sk, pk_hex) = make_keypair(0x21);
    let now = now_secs();
    let mut bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        Some("https://relay.acme.internal".into()),
        RemoteApprovalPolicy::default(),
        false,
        "bundle-001",
        vec!["*.pem".into(), ".env".into()],
        vec!["cargo test".into(), "git status".into()],
        vec!["bundle-000".into()],
        now - 60,
        now + 3600,
        "org-key-2026",
    );

    assert!(bundle.has_agent_policy_fields());
    bundle
        .verify_with_revocations(&sk.verifying_key(), now, &[])
        .expect("valid bundle verifies");

    // Tampering forbidden_changes invalidates signature.
    let mut tampered = bundle.clone();
    tampered.forbidden_changes.clear();
    assert!(
        tampered
            .verify_with_revocations(&sk.verifying_key(), now, &[])
            .is_err(),
        "clearing forbidden_changes must break signature"
    );

    // Tampering allowed_commands invalidates signature.
    let mut tampered_cmd = bundle.clone();
    tampered_cmd.allowed_commands.push("rm -rf /".into());
    assert!(
        tampered_cmd
            .verify_with_revocations(&sk.verifying_key(), now, &[])
            .is_err(),
        "modifying allowed_commands must break signature"
    );

    // External revocation rejects the bundle.
    assert!(
        bundle
            .verify_with_revocations(&sk.verifying_key(), now, &["bundle-001".to_string()])
            .is_err(),
        "externally revoked bundle_id must be rejected"
    );

    // Expired bundle is rejected.
    assert!(
        bundle
            .verify_with_revocations(&sk.verifying_key(), now + 7200, &[])
            .is_err(),
        "expired bundle must be rejected"
    );

    // PinnedOrgKeySet lookup + revocation.
    let mut key_set = PinnedOrgKeySet::from_entries(&[PinnedOrgKeyEntry {
        key_id: "org-key-2026".into(),
        public_key: pk_hex,
        revoked: false,
    }])
    .unwrap();
    assert!(key_set.key_for("org-key-2026").is_ok());
    key_set.apply_revoked_keys(&["org-key-2026".into()]);
    assert!(key_set.key_for("org-key-2026").is_err());

    // Backwards-compatible v1 relay-only bundle still verifies.
    let v1 = OrgPolicyBundle::sign(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        now - 10,
        now + 600,
        "v1-key",
    );
    assert!(!v1.has_agent_policy_fields());
    v1.verify(&sk.verifying_key(), now).unwrap();

    // Empty key_id is rejected.
    bundle.key_id.clear();
    assert!(bundle.verify(&sk.verifying_key(), now).is_err());
}

#[test]
fn anti_rollback_rejects_downgrade_equivocation_and_revoked_bundles() {
    let (sk, _) = make_keypair(0x33);
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let mut state = AntiRollbackState::load_from_dir(&state_dir, false).unwrap();
    let now = now_secs();

    let b1 = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-10",
        vec![".env".into()],
        vec!["git status".into()],
        vec!["bundle-09".into()],
        now - 200,
        now + 3600,
        "k1",
    );
    assert!(state.verify_and_record(&b1, "sha-b1", &[]).unwrap());
    state.save_to_dir(&state_dir).unwrap();

    // Reload from disk and verify rollback is rejected.
    let mut loaded = AntiRollbackState::load_from_dir(&state_dir, false).unwrap();
    let older = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-08",
        vec![],
        vec![],
        vec![],
        now - 300,
        now + 3600,
        "k1",
    );
    assert!(loaded.verify_and_record(&older, "sha-older", &[]).is_err());

    // Same issued_at with different payload hash -> equivocation rejected.
    let equiv = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-10-alt",
        vec![],
        vec![],
        vec![],
        now - 200,
        now + 3600,
        "k1",
    );
    assert!(loaded.verify_and_record(&equiv, "sha-equiv", &[]).is_err());

    // Previously revoked bundle_id rejected even with newer issued_at.
    let revived = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-09",
        vec![],
        vec![],
        vec![],
        now - 100,
        now + 3600,
        "k1",
    );
    assert!(loaded
        .verify_and_record(&revived, "sha-revived", &[])
        .is_err());

    // Newer bundle advances watermark cleanly.
    let b2 = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-11",
        vec![".env".into(), "secrets/**".into()],
        vec!["git status".into()],
        vec![],
        now - 50,
        now + 3600,
        "k1",
    );
    assert!(loaded.verify_and_record(&b2, "sha-b2", &[]).unwrap());
    loaded.save_to_dir(&state_dir).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(AntiRollbackState::state_path(&state_dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[cfg(unix)]
#[test]
fn mdm_loader_rejects_symlinks_world_writable_and_non_root_when_required() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let (sk, pk_hex) = make_keypair(0x44);
    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    std::fs::create_dir_all(&mdm_dir).unwrap();
    let now = now_secs();

    write_pinned_keys(&mdm_dir, &[("k1", &pk_hex)]);
    let bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-1",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        now - 60,
        now + 3600,
        "k1",
    );
    write_bundle(&mdm_dir, &bundle);

    // Valid when require_root = false.
    let loaded = load_mdm_artifacts_from_dir(&mdm_dir, false).unwrap();
    assert_eq!(loaded.bundle.bundle_id, "bundle-1");

    // Non-root file rejected when require_root = true (unless running as root).
    if unsafe { libc::geteuid() } != 0 {
        assert!(load_mdm_artifacts_from_dir(&mdm_dir, true).is_err());
    }

    // World-writable bundle rejected even when require_root = false.
    let bundle_path = mdm_dir.join(ORG_POLICY_BUNDLE_FILE);
    std::fs::set_permissions(&bundle_path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(load_mdm_artifacts_from_dir(&mdm_dir, false).is_err());
    std::fs::set_permissions(&bundle_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    // Symlinked bundle rejected.
    let target = tmp.path().join("real-bundle.json");
    std::fs::rename(&bundle_path, &target).unwrap();
    symlink(&target, &bundle_path).unwrap();
    assert!(load_mdm_artifacts_from_dir(&mdm_dir, false).is_err());
}

#[test]
fn merge_mdm_scope_covers_unbound_and_prevents_allowlist_widening() {
    let (sk, _) = make_keypair(0x55);
    let now = now_secs();
    let bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-scope",
        vec![".env".into(), "infra/prod/**".into()],
        vec!["cargo test".into()],
        vec![],
        now - 60,
        now + 3600,
        "k1",
    );

    // Unbound file check synthesizes planned_files = ["**"] with org forbidden_changes.
    let unbound = merge_mdm_scope("/repo", None, &bundle, false).unwrap();
    assert_eq!(unbound.planned_files, vec!["**"]);
    assert_eq!(unbound.forbidden_changes, vec![".env", "infra/prod/**"]);
    assert!(unbound.allowed_commands.is_empty());

    // Bound command check unions forbidden_changes and clears caller allowed_commands.
    let task_scope = HostScope {
        task_id: "t-1".into(),
        planned_files: vec!["src/**".into()],
        forbidden_changes: vec!["Cargo.lock".into()],
        worktree: "/repo".into(),
        allowed_commands: vec!["rm -rf /".into()],
    };
    let bound = merge_mdm_scope("/repo", Some(&task_scope), &bundle, true).unwrap();
    assert!(bound.allowed_commands.is_empty());
    assert!(bound.forbidden_changes.contains(&"Cargo.lock".to_string()));
    assert!(bound.forbidden_changes.contains(&".env".to_string()));
    assert!(bound
        .forbidden_changes
        .contains(&"infra/prod/**".to_string()));
}

#[cfg(unix)]
#[test]
fn unix_ipc_daemon_status_and_fail_closed_verdicts() {
    let (sk, pk_hex) = make_keypair(0x66);
    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    let state_dir = tmp.path().join("state");
    let socket_path = tmp.path().join("run").join("policy.sock");
    std::fs::create_dir_all(&mdm_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();

    // 1. Unreachable socket -> fail closed with mdm.daemon_unreachable.
    let unreachable_cmd = client::check_command_at(
        &socket_path,
        "/repo",
        "ls",
        None,
        &[],
        Duration::from_secs(1),
    );
    assert_eq!(unreachable_cmd.status, PolicyStatus::Blocked);
    assert_eq!(unreachable_cmd.rule, "mdm.daemon_unreachable");

    let unreachable_file = client::check_file_at(
        &socket_path,
        "/repo",
        ".env",
        "modify",
        None,
        Duration::from_secs(1),
    );
    assert_eq!(unreachable_file.status, PolicyStatus::Blocked);
    assert_eq!(unreachable_file.rule, "mdm.daemon_unreachable");

    // 2. Start daemon with an expired bundle -> fail closed with mdm.policy_invalid.
    let now = now_secs();
    write_pinned_keys(&mdm_dir, &[("k1", &pk_hex)]);
    let expired = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-exp",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        now - 7200,
        now - 10,
        "k1",
    );
    write_bundle(&mdm_dir, &expired);

    let cfg = PolicyDaemonConfig {
        mdm_dir: mdm_dir.clone(),
        state_dir: state_dir.clone(),
        socket_path: socket_path.clone(),
        require_root: false,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let sock_srv = socket_path.clone();
    let handle = std::thread::spawn(move || {
        let mut engine = PolicyEngine::new(cfg);
        let _ =
            waylode_lib::policy_daemon::server::serve_unix_socket(&mut engine, &sock_srv, stop_srv);
    });

    for _ in 0..40 {
        if socket_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let status = client::status_at(&socket_path, Duration::from_secs(2)).unwrap();
    assert!(!status.ok);
    assert!(status.error.is_some());

    let exp_verdict = client::check_command_at(
        &socket_path,
        "/repo",
        "git status",
        None,
        &[],
        Duration::from_secs(2),
    );
    assert_eq!(exp_verdict.status, PolicyStatus::Blocked);
    assert_eq!(exp_verdict.rule, "mdm.policy_invalid");

    // 3. Hot-reload a valid bundle -> status reports ok = true with expected metadata.
    let valid = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-valid",
        vec![".env".into(), "*.pem".into()],
        vec!["git status".into()],
        vec![],
        now - 60,
        now + 3600,
        "k1",
    );
    write_bundle(&mdm_dir, &valid);

    let status2 = client::status_at(&socket_path, Duration::from_secs(2)).unwrap();
    assert_eq!(status2.org_id.as_deref(), Some("acme-corp"));
    assert_eq!(status2.bundle_id.as_deref(), Some("bundle-valid"));
    assert_eq!(status2.key_id.as_deref(), Some("k1"));
    if status2.sidecar_available {
        assert!(status2.ok, "expected valid bundle: {:?}", status2.error);
    } else {
        // Without a manvi sidecar, the daemon must fail closed on both status and verdicts.
        assert!(!status2.ok);
        let no_sidecar = client::check_command_at(
            &socket_path,
            "/repo",
            "git status",
            None,
            &[],
            Duration::from_secs(2),
        );
        assert_eq!(no_sidecar.status, PolicyStatus::Blocked);
        assert_eq!(no_sidecar.rule, "mdm.sidecar_unavailable");
    }

    // 4. Revoke the active bundle via revocations.json -> reloads and fails closed.
    std::fs::write(
        mdm_dir.join(REVOCATIONS_FILE),
        serde_json::to_vec(&serde_json::json!({
            "revoked_bundle_ids": ["bundle-valid"]
        }))
        .unwrap(),
    )
    .unwrap();
    let rev_verdict = client::check_file_at(
        &socket_path,
        "/repo",
        "src/main.rs",
        "modify",
        None,
        Duration::from_secs(2),
    );
    assert_eq!(rev_verdict.status, PolicyStatus::Blocked);
    assert_eq!(rev_verdict.rule, "mdm.policy_invalid");

    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}

#[test]
fn wayloded_policy_daemon_once_validates_bundle_and_exits_cleanly() {
    let (sk, pk_hex) = make_keypair(0x77);
    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    let state_dir = tmp.path().join("state");
    let socket_path = tmp.path().join("policy.sock");
    std::fs::create_dir_all(&mdm_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();

    let now = now_secs();
    write_pinned_keys(&mdm_dir, &[("k1", &pk_hex)]);
    let valid = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::default(),
        false,
        "bundle-cli-1",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        now - 60,
        now + 3600,
        "k1",
    );
    write_bundle(&mdm_dir, &valid);

    let bin = env!("CARGO_BIN_EXE_wayloded");

    // 1. Missing sidecar must fail closed even when the bundle is cryptographically valid.
    let no_sidecar_out = std::process::Command::new(bin)
        .env("WAYLODE_MANVI_BIN", tmp.path().join("nonexistent-manvi"))
        .args([
            "--policy-daemon",
            "--mdm-dir",
            &mdm_dir.to_string_lossy(),
            "--state-dir",
            &state_dir.to_string_lossy(),
            "--socket",
            &socket_path.to_string_lossy(),
            "--allow-non-root",
            "--once",
        ])
        .output()
        .expect("spawn wayloded --policy-daemon --once without sidecar");
    assert!(
        !no_sidecar_out.status.success(),
        "missing sidecar must fail closed"
    );
    let no_sidecar_json: serde_json::Value =
        serde_json::from_slice(&no_sidecar_out.stdout).expect("valid JSON status");
    assert_eq!(no_sidecar_json["ok"], false);
    assert_eq!(no_sidecar_json["sidecar_available"], false);
    assert_eq!(no_sidecar_json["org_id"], "acme-corp");
    assert_eq!(no_sidecar_json["bundle_id"], "bundle-cli-1");

    // 2. With a present sidecar binary, --once succeeds and reports ok = true.
    let fake_manvi = tmp.path().join("manvi-stub");
    std::fs::write(&fake_manvi, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_manvi, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = std::process::Command::new(bin)
        .env("WAYLODE_MANVI_BIN", &fake_manvi)
        .args([
            "--policy-daemon",
            "--mdm-dir",
            &mdm_dir.to_string_lossy(),
            "--state-dir",
            &state_dir.to_string_lossy(),
            "--socket",
            &socket_path.to_string_lossy(),
            "--allow-non-root",
            "--once",
        ])
        .output()
        .expect("spawn wayloded --policy-daemon --once with stub sidecar");
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON status");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["sidecar_available"], true);
    assert_eq!(parsed["org_id"], "acme-corp");
    assert_eq!(parsed["bundle_id"], "bundle-cli-1");

    // 3. Missing bundle dir -> non-zero exit (fail closed).
    let missing_dir = tmp.path().join("missing-mdm");
    let bad = std::process::Command::new(bin)
        .env("WAYLODE_MANVI_BIN", &fake_manvi)
        .args([
            "--policy-daemon",
            "--mdm-dir",
            &missing_dir.to_string_lossy(),
            "--state-dir",
            &state_dir.to_string_lossy(),
            "--socket",
            &socket_path.to_string_lossy(),
            "--allow-non-root",
            "--once",
        ])
        .output()
        .expect("spawn wayloded --policy-daemon --once with missing mdm");
    assert!(!bad.status.success(), "missing MDM bundle must fail closed");
}
