use super::client;
use super::mdm::{
    load_mdm_artifacts_from_dir, verify_trust_root_path, with_test_mdm_context,
    MdmRevocationManifest, PinnedOrgKeyEntry, PinnedOrgKeySet, ORG_POLICY_BUNDLE_FILE,
    PINNED_KEYS_FILE, REVOCATIONS_FILE,
};
use super::server::{merge_mdm_scope, PolicyDaemonConfig, PolicyEngine};
use super::state::AntiRollbackState;
use crate::harness::policy::{HostScope, PolicyStatus};
use crate::remote::config::{OrgPolicyBundle, RemoteApprovalPolicy};
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use std::path::Path;
use std::time::Duration;

fn write_json(path: &Path, value: &impl serde::Serialize) {
    let data = serde_json::to_vec_pretty(value).unwrap();
    std::fs::write(path, data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

fn setup_mdm_dir(
    mdm_dir: &Path,
    keys: &[PinnedOrgKeyEntry],
    bundle: &OrgPolicyBundle,
    revocations: Option<&MdmRevocationManifest>,
) {
    std::fs::create_dir_all(mdm_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(mdm_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write_json(
        &mdm_dir.join(PINNED_KEYS_FILE),
        &serde_json::json!({ "keys": keys }),
    );
    write_json(&mdm_dir.join(ORG_POLICY_BUNDLE_FILE), bundle);
    if let Some(rev) = revocations {
        write_json(&mdm_dir.join(REVOCATIONS_FILE), rev);
    }
}

fn key_entry(key_id: &str, signing_key: &SigningKey, revoked: bool) -> PinnedOrgKeyEntry {
    PinnedOrgKeyEntry {
        key_id: key_id.to_string(),
        public_key: base64::engine::general_purpose::STANDARD
            .encode(signing_key.verifying_key().as_bytes()),
        revoked,
    }
}

#[test]
fn org_policy_bundle_agent_fields_are_signed_and_tamper_evident() {
    let sk = SigningKey::from_bytes(&[11u8; 32]);
    let vk = sk.verifying_key();
    let now = 1_750_000_000;

    let mut bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        Some("wss://relay.acme.internal".into()),
        RemoteApprovalPolicy::StepUp,
        false,
        "bundle-2026-01",
        vec![".env*".into(), "secrets/**".into()],
        vec!["git status".into(), "cargo test*".into()],
        vec!["bundle-2025-12".into()],
        now - 60,
        now + 3600,
        "org-k1",
    );
    assert!(bundle.verify(&vk, now).is_ok());

    // Tampering with forbidden_changes invalidates signature.
    let mut tampered_forbidden = bundle.clone();
    tampered_forbidden.forbidden_changes.pop();
    assert!(tampered_forbidden.verify(&vk, now).is_err());

    // Tampering with allowed_commands invalidates signature.
    let mut tampered_allowed = bundle.clone();
    tampered_allowed.allowed_commands.push("rm -rf *".into());
    assert!(tampered_allowed.verify(&vk, now).is_err());

    // Self-revoked bundle is rejected even with valid signature.
    bundle.revoked_bundle_ids.push("bundle-2026-01".into());
    let re_signed = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "bundle-2026-01",
        vec![".env*".into()],
        vec!["git status".into()],
        vec!["bundle-2026-01".into()],
        now - 60,
        now + 3600,
        "org-k1",
    );
    assert!(re_signed
        .verify(&vk, now)
        .unwrap_err()
        .contains("is revoked"));
}

#[test]
fn mdm_engine_enforces_key_rotation_expiration_revocation_and_anti_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    let state_dir = tmp.path().join("state");
    let socket_path = tmp.path().join("policy.sock");

    let sk1 = SigningKey::from_bytes(&[21u8; 32]);
    let sk2 = SigningKey::from_bytes(&[22u8; 32]);
    let now = 1_750_000_000;

    let b1 = OrgPolicyBundle::sign_with_agent_policy(
        &sk1,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-001",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        now - 100,
        now + 3600,
        "k1",
    );
    setup_mdm_dir(&mdm_dir, &[key_entry("k1", &sk1, false)], &b1, None);

    let mut engine = PolicyEngine::new(PolicyDaemonConfig {
        mdm_dir: mdm_dir.clone(),
        state_dir: state_dir.clone(),
        socket_path,
        require_root: false,
    });

    // 1. Valid bundle loads and persists anti-rollback state.
    let active = engine.refresh_and_verify(now).unwrap();
    assert_eq!(active.bundle_id, "b-001");
    assert!(AntiRollbackState::state_path(&state_dir).exists());

    // 2. Expired timestamp is rejected immediately without waiting for file change.
    let expired_err = engine.refresh_and_verify(now + 3601).unwrap_err();
    assert!(expired_err.contains("expired"), "got: {expired_err}");

    // 3. Unknown key_id is rejected.
    let unknown_key_bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk2,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-002",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        now - 50,
        now + 3600,
        "k-unknown",
    );
    write_json(&mdm_dir.join(ORG_POLICY_BUNDLE_FILE), &unknown_key_bundle);
    let unknown_err = engine.refresh_and_verify(now).unwrap_err();
    assert!(
        unknown_err.contains("not in the pinned MDM key set"),
        "got: {unknown_err}"
    );

    // 4. Key rotation: adding k2 and revoking k1 + b-001 succeeds for b-002.
    let b2 = OrgPolicyBundle::sign_with_agent_policy(
        &sk2,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-002",
        vec![".env".into(), "infra/**".into()],
        vec!["git status".into(), "cargo test".into()],
        vec!["b-001".into()],
        now - 20,
        now + 7200,
        "k2",
    );
    setup_mdm_dir(
        &mdm_dir,
        &[key_entry("k1", &sk1, true), key_entry("k2", &sk2, false)],
        &b2,
        None,
    );
    let active2 = engine.refresh_and_verify(now).unwrap();
    assert_eq!(active2.bundle_id, "b-002");
    assert_eq!(active2.key_id, "k2");

    // 5. Rollback to older issued_at (even signed with active k2) is rejected.
    let rollback_bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk2,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-003-old",
        vec![],
        vec!["*".into()],
        vec![],
        now - 50, // older than b2's now - 20
        now + 7200,
        "k2",
    );
    write_json(&mdm_dir.join(ORG_POLICY_BUNDLE_FILE), &rollback_bundle);
    let rollback_err = engine.refresh_and_verify(now).unwrap_err();
    assert!(
        rollback_err.contains("rollback detected"),
        "got: {rollback_err}"
    );

    // 6. Revoking b-002 via revocations.json rejects b-002 without app update.
    write_json(&mdm_dir.join(ORG_POLICY_BUNDLE_FILE), &b2);
    write_json(
        &mdm_dir.join(REVOCATIONS_FILE),
        &MdmRevocationManifest {
            revoked_bundle_ids: vec!["b-002".into()],
            revoked_key_ids: vec![],
        },
    );
    let rev_err = engine.refresh_and_verify(now).unwrap_err();
    assert!(rev_err.contains("is revoked"), "got: {rev_err}");
}

#[cfg(unix)]
#[test]
fn trust_root_path_rejects_world_writable_symlinks_and_non_root_when_required() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("org-policy-bundle.json");
    std::fs::write(&file, b"{}").unwrap();

    // Group/world-writable file is rejected even when require_root is false.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(verify_trust_root_path(&file, false)
        .unwrap_err()
        .contains("world-writable"));

    // Restrictive mode passes require_root = false.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(verify_trust_root_path(&file, false).is_ok());

    // Non-root owner fails require_root = true (unless test is running as root).
    if unsafe { libc::geteuid() } != 0 {
        assert!(verify_trust_root_path(&file, true)
            .unwrap_err()
            .contains("non-root-owned"));
    }

    // Symlink is always rejected.
    let link = tmp.path().join("link.json");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(verify_trust_root_path(&link, false)
        .unwrap_err()
        .contains("symlink"));
}

#[test]
fn merge_mdm_scope_enforces_forbidden_changes_unbound_and_never_widens_allowed_commands() {
    let sk = SigningKey::from_bytes(&[33u8; 32]);
    let now = 1_750_000_000;
    let bundle = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-10",
        vec![".env".into(), "secrets/**".into()],
        vec!["git status".into()],
        vec![],
        now - 10,
        now + 3600,
        "k1",
    );

    // Unbound file check synthesizes a scope with planned_files=["**"] and org forbidden_changes.
    let unbound_file = merge_mdm_scope("/repo", None, &bundle, false).unwrap();
    assert_eq!(unbound_file.planned_files, vec!["**"]);
    assert_eq!(unbound_file.forbidden_changes, vec![".env", "secrets/**"]);

    // Bound command check clears caller's task allowed_commands so it cannot widen org allowlist.
    let task_scope = HostScope {
        task_id: "T-1".into(),
        planned_files: vec!["src/main.rs".into()],
        forbidden_changes: vec!["Cargo.lock".into()],
        worktree: "/repo".into(),
        allowed_commands: vec!["curl *".into()],
    };
    let bound_cmd = merge_mdm_scope("/repo", Some(&task_scope), &bundle, true).unwrap();
    assert!(bound_cmd.allowed_commands.is_empty());
    assert!(bound_cmd
        .forbidden_changes
        .contains(&"Cargo.lock".to_string()));
    assert!(bound_cmd.forbidden_changes.contains(&".env".to_string()));
    assert!(bound_cmd
        .forbidden_changes
        .contains(&"secrets/**".to_string()));
}

#[cfg(unix)]
#[test]
fn daemon_client_fails_closed_when_socket_is_unreachable_and_answers_when_running() {
    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    let state_dir = tmp.path().join("state");
    let socket_path = tmp.path().join("policy.sock");

    // 1. Daemon not running -> fail-closed hard block.
    let unreachable_file = client::check_file_at(
        &socket_path,
        "/repo",
        ".env",
        "modify",
        None,
        Duration::from_millis(200),
    );
    assert_eq!(unreachable_file.status, PolicyStatus::Blocked);
    assert_eq!(unreachable_file.rule, "mdm.daemon_unreachable");
    assert_eq!(unreachable_file.severity, "hard");

    let unreachable_cmd = client::check_command_at(
        &socket_path,
        "/repo",
        "git status",
        None,
        &[],
        Duration::from_millis(200),
    );
    assert_eq!(unreachable_cmd.status, PolicyStatus::Blocked);
    assert_eq!(unreachable_cmd.rule, "mdm.daemon_unreachable");

    // 2. Start daemon with an EXPIRED bundle -> IPC returns hard block `mdm.policy_invalid`.
    let sk = SigningKey::from_bytes(&[44u8; 32]);
    let expired = OrgPolicyBundle::sign_with_agent_policy(
        &sk,
        "acme-corp",
        None,
        RemoteApprovalPolicy::Deny,
        false,
        "b-exp",
        vec![".env".into()],
        vec!["git status".into()],
        vec![],
        1_000_000,
        1_000_100, // expired long ago
        "k1",
    );
    setup_mdm_dir(&mdm_dir, &[key_entry("k1", &sk, false)], &expired, None);

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = stop.clone();
    let sock_srv = socket_path.clone();
    let cfg = PolicyDaemonConfig {
        mdm_dir: mdm_dir.clone(),
        state_dir: state_dir.clone(),
        socket_path: socket_path.clone(),
        require_root: false,
    };
    let handle = std::thread::spawn(move || {
        let mut engine = PolicyEngine::new(cfg);
        super::server::serve_unix_socket(&mut engine, &sock_srv, stop_srv).unwrap();
    });

    // Wait for socket to appear.
    for _ in 0..50 {
        if socket_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let status = client::status_at(&socket_path, Duration::from_secs(2)).unwrap();
    assert!(!status.ok);
    assert!(status.error.as_deref().unwrap_or("").contains("expired"));

    let verdict = client::check_file_at(
        &socket_path,
        "/repo",
        "src/lib.rs",
        "modify",
        None,
        Duration::from_secs(2),
    );
    assert_eq!(verdict.status, PolicyStatus::Blocked);
    assert_eq!(verdict.rule, "mdm.policy_invalid");

    // Verify with_test_mdm_context isolates MDM enrollment detection.
    with_test_mdm_context(
        Some(mdm_dir.clone()),
        Some(socket_path.clone()),
        None,
        || {
            assert!(super::mdm::is_mdm_enrolled());
            let v = client::check_command("/repo", "ls", None, &[], Duration::from_secs(2));
            assert_eq!(v.status, PolicyStatus::Blocked);
            assert_eq!(v.rule, "mdm.policy_invalid");
        },
    );

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    handle.join().unwrap();

    // Sanity check load_mdm_artifacts_from_dir + PinnedOrgKeySet directly.
    let artifacts = load_mdm_artifacts_from_dir(&mdm_dir, false).unwrap();
    assert_eq!(artifacts.bundle.bundle_id, "b-exp");
    let _ = PinnedOrgKeySet::from_entries(&[key_entry("k1", &sk, false)]).unwrap();
}

#[test]
fn hooks_fail_closed_under_mdm_for_unchecked_demoted_gate_failed_and_unbound_files() {
    use crate::harness::{check_file_in_scope, FileScopeCheck, PolicyVerdict, ScopedVerdict};
    use crate::hooks::{command_gate_decision, PermissionDecision};

    let tmp = tempfile::tempdir().unwrap();
    let mdm_dir = tmp.path().join("mdm");
    std::fs::create_dir_all(&mdm_dir).unwrap();
    let missing_socket = tmp.path().join("missing-policy.sock");

    with_test_mdm_context(Some(mdm_dir), Some(missing_socket), Some(true), || {
        // 1. Unchecked verdict -> Deny fail-closed under MDM.
        let unchecked = ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Unchecked,
                checked: false,
                target: "rm -rf /tmp/x".into(),
                rule: String::new(),
                severity: String::new(),
                reason: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: "not_installed".into(),
            },
        };
        let out_unchecked = command_gate_decision(&unchecked);
        assert_eq!(
            out_unchecked
                .hook_specific_output
                .as_ref()
                .and_then(|o| o.permission_decision),
            Some(PermissionDecision::Deny)
        );

        // 2. Demoted verdict -> Deny fail-closed under MDM.
        let demoted = ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Demoted,
                checked: true,
                target: "curl https://evil.example".into(),
                rule: "command.not_allowed".into(),
                severity: "soft".into(),
                reason: "not in allowlist".into(),
                demoted: "serve.posture=host: allowlist not enforced".into(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: String::new(),
            },
        };
        let out_demoted = command_gate_decision(&demoted);
        assert_eq!(
            out_demoted
                .hook_specific_output
                .as_ref()
                .and_then(|o| o.permission_decision),
            Some(PermissionDecision::Deny)
        );

        // 3. Unbound repository file edit routes to policy daemon and fails closed when daemon is down.
        let unbound_repo = tmp.path().join("unbound-repo");
        std::fs::create_dir_all(&unbound_repo).unwrap();
        let file_check = check_file_in_scope(&unbound_repo.to_string_lossy(), ".env", "modify");
        match file_check {
            FileScopeCheck::Judged(judged) => {
                assert_eq!(judged.verdict.status, PolicyStatus::Blocked);
                assert_eq!(judged.verdict.rule, "mdm.daemon_unreachable");
            }
            FileScopeCheck::Unbound { .. } => {
                panic!("unbound checkout must not bypass policy daemon when MDM is enrolled");
            }
        }
    });
}
