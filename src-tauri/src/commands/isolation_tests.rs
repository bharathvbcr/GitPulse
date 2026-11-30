use super::*;
use crate::isolation::backend::{ContainerLaneStats, ContainerLaunchConfig, ManagedContainerInfo};
use crate::isolation::effective::{
    read_and_verify_floor_in_dir, unix_secs_now, verify_managed_paths_ownership,
    ENTERPRISE_FLOOR_FILE, ENTERPRISE_KEY_ID_FILE, ENTERPRISE_PUBKEY_FILE,
};
use crate::isolation::egress_proxy::EgressDecision;
use crate::isolation::policy::{
    EnterprisePostureFloor, IsolationPosture, SignedEnterpriseFloorBundle,
};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use std::sync::Mutex;

struct FakeContainerBackend {
    kind: ContainerRuntimeKind,
    managed: Vec<ManagedContainerInfo>,
    removed: Mutex<Vec<String>>,
}

impl ContainerBackend for FakeContainerBackend {
    fn kind(&self) -> ContainerRuntimeKind {
        self.kind
    }

    fn probe(&self) -> BackendProbe {
        BackendProbe {
            kind: self.kind,
            available: true,
            version: Some("1.0-fake".into()),
            detail: "fake backend".into(),
        }
    }

    fn build_run_args(&self, _cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn start_lane(&self, cfg: &ContainerLaunchConfig) -> Result<String, String> {
        Ok(cfg.lane_id.clone())
    }

    fn stop_lane(&self, _lane_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn pause_lane(&self, _lane_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn unpause_lane(&self, _lane_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
        Ok(ContainerLaneStats {
            lane_id: lane_id.to_owned(),
            memory_used_bytes: None,
            memory_limit_bytes: None,
            cpu_percent: None,
            pids_current: None,
        })
    }

    fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
        Ok(self.managed.clone())
    }

    fn remove_container(&self, id_or_name: &str) -> Result<(), String> {
        self.removed.lock().unwrap().push(id_or_name.to_owned());
        Ok(())
    }
}

#[test]
fn set_policy_in_dir_persists_upgrades_and_guards_every_weakening() {
    let dir = tempfile::tempdir().unwrap();

    let strict = IsolationPolicy {
        posture: IsolationPosture::Container,
        egress: crate::isolation::policy::EgressPolicy {
            mode: EgressMode::DenyAll,
            ..Default::default()
        },
        deny_read: vec!["~/.ssh".into(), "~/.aws".into()],
        deny_write: vec![".git/hooks".into()],
        break_glass_devcontainer: false,
        ..IsolationPolicy::default()
    };
    let saved = set_isolation_policy_in_dir(dir.path(), strict.clone(), None).unwrap();
    assert_eq!(saved.saved_policy, strict);

    // Tightening changes (adding deny_read/deny_write) succeed without confirmation.
    let tighter = IsolationPolicy {
        deny_read: vec!["~/.ssh".into(), "~/.aws".into(), "~/.npmrc".into()],
        deny_write: vec![".git/hooks".into(), ".git/config".into()],
        ..strict.clone()
    };
    assert!(!is_weakening_change(&strict, &tighter));
    set_isolation_policy_in_dir(dir.path(), tighter.clone(), None).unwrap();

    // Every weakening dimension MUST refuse unless confirm_downgrade == Some(true).
    let weakening_cases = [
        (
            "posture downgrade",
            IsolationPolicy {
                posture: IsolationPosture::Contained,
                ..tighter.clone()
            },
        ),
        (
            "egress DenyAll -> Allowlist",
            IsolationPolicy {
                egress: crate::isolation::policy::EgressPolicy {
                    mode: EgressMode::Allowlist,
                    ..tighter.egress.clone()
                },
                ..tighter.clone()
            },
        ),
        (
            "egress DenyAll -> Open",
            IsolationPolicy {
                egress: crate::isolation::policy::EgressPolicy {
                    mode: EgressMode::Open,
                    ..tighter.egress.clone()
                },
                ..tighter.clone()
            },
        ),
        (
            "remove deny_read entry",
            IsolationPolicy {
                deny_read: vec!["~/.ssh".into()],
                ..tighter.clone()
            },
        ),
        (
            "remove deny_write entry",
            IsolationPolicy {
                deny_write: vec![".git/hooks".into()],
                ..tighter.clone()
            },
        ),
        (
            "enable break_glass_devcontainer",
            IsolationPolicy {
                break_glass_devcontainer: true,
                ..tighter.clone()
            },
        ),
    ];

    for (label, candidate) in &weakening_cases {
        assert!(is_weakening_change(&tighter, candidate), "{label}");
        let err = set_isolation_policy_in_dir(dir.path(), candidate.clone(), Some(false))
            .expect_err(&format!("{label} must refuse without confirmation"));
        assert!(
            err.contains("downgrade confirmation required"),
            "{label}: unexpected error {err}"
        );
        assert_eq!(load_policy(dir.path()).unwrap(), tighter, "{label}");
    }

    // Also check Allowlist -> Open weakening refusal.
    let allowlist_base = IsolationPolicy {
        egress: crate::isolation::policy::EgressPolicy {
            mode: EgressMode::Allowlist,
            ..tighter.egress.clone()
        },
        ..tighter.clone()
    };
    set_isolation_policy_in_dir(dir.path(), allowlist_base.clone(), Some(true)).unwrap();
    let to_open = IsolationPolicy {
        egress: crate::isolation::policy::EgressPolicy {
            mode: EgressMode::Open,
            ..allowlist_base.egress.clone()
        },
        ..allowlist_base.clone()
    };
    let open_err = set_isolation_policy_in_dir(dir.path(), to_open.clone(), None)
        .expect_err("Allowlist -> Open must refuse without confirmation");
    assert!(
        open_err.contains("egress.mode allowlist -> open"),
        "{open_err}"
    );

    let confirmed = set_isolation_policy_in_dir(dir.path(), to_open.clone(), Some(true)).unwrap();
    assert_eq!(confirmed.saved_policy.egress.mode, EgressMode::Open);
}

#[test]
fn enforce_floor_verifies_ed25519_key_id_and_trust_levels() {
    let dir = tempfile::tempdir().unwrap();
    let sk = SigningKey::from_bytes(&[9u8; 32]);
    let vk = sk.verifying_key();
    let now = unix_secs_now();

    let floor = EnterprisePostureFloor {
        min_posture: IsolationPosture::Container,
        mandatory_deny_read: vec!["~/.ssh".into()],
        allowed_domains_cap: vec!["api.anthropic.com".into()],
        allow_break_glass_devcontainer: false,
    };
    let mut bundle = SignedEnterpriseFloorBundle {
        org_id: "acme-corp".into(),
        floor,
        issued_at: now - 60,
        expires_at: now + 3600,
        key_id: "corp-key-1".into(),
        sig_ed25519_b64: String::new(),
    };
    let sig = sk.sign(&bundle.signing_bytes());
    bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

    std::fs::write(
        dir.path().join(ENTERPRISE_FLOOR_FILE),
        serde_json::to_string_pretty(&bundle).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.path().join(ENTERPRISE_PUBKEY_FILE),
        base64::engine::general_purpose::STANDARD.encode(vk.to_bytes()),
    )
    .unwrap();
    std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "corp-key-1\n").unwrap();

    let local_verified = read_and_verify_floor_in_dir(dir.path(), false)
        .unwrap()
        .expect("verified floor");
    assert_eq!(local_verified.trust_level, FloorTrustLevel::LocalAdvisory);
    assert_eq!(local_verified.org_id, "acme-corp");

    let enforced = enforce_floor_with_config_dir(
        Some(dir.path()),
        Some(IsolationPolicy {
            posture: IsolationPosture::Native,
            ..IsolationPolicy::default()
        }),
    )
    .unwrap();
    assert_eq!(enforced.saved_policy.posture, IsolationPosture::Native);
    assert_eq!(enforced.policy.posture, IsolationPosture::Container);
    assert_eq!(enforced.trust_level, FloorTrustLevel::LocalAdvisory);
    assert_eq!(enforced.org_id.as_deref(), Some("acme-corp"));
    assert!(!enforced.violations.is_empty());

    // User-owned temp directories (and non-root parents) must never be elevated to EnterpriseEnforced.
    #[cfg(unix)]
    {
        let err = read_and_verify_floor_in_dir(dir.path(), true)
            .err()
            .expect("user-owned path must fail admin ownership check");
        assert!(err.contains("root-owned/non-writable"), "{err}");
    }
    let managed_parent = dir.path().join("parent");
    let managed_dir = managed_parent.join("managed");
    let managed_file = managed_dir.join(ENTERPRISE_FLOOR_FILE);
    let parent_err = verify_managed_paths_ownership(&managed_dir, &[&managed_file], |p| {
        Ok(p != managed_parent.as_path())
    })
    .expect_err("non-root managed parent directory must be rejected");
    assert!(
        parent_err.contains("parent") && parent_err.contains("root-owned/non-writable"),
        "{parent_err}"
    );
    let dir_err = verify_managed_paths_ownership(&managed_dir, &[&managed_file], |p| {
        Ok(p != managed_dir.as_path())
    })
    .expect_err("non-root managed directory must be rejected");
    assert!(
        dir_err.contains("dir") && dir_err.contains("root-owned/non-writable"),
        "{dir_err}"
    );

    // Key-id mismatch must be rejected even with a valid signature for another key_id.
    std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "wrong-key-id\n").unwrap();
    let mismatch_err = read_and_verify_floor_in_dir(dir.path(), false)
        .err()
        .expect("key_id mismatch must fail");
    assert!(
        mismatch_err.contains("does not match pinned key_id"),
        "{mismatch_err}"
    );

    // Restore matching key_id, corrupt signature, and verify rejection.
    std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "corp-key-1\n").unwrap();
    bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode([0u8; 64]);
    std::fs::write(
        dir.path().join(ENTERPRISE_FLOOR_FILE),
        serde_json::to_string_pretty(&bundle).unwrap(),
    )
    .unwrap();
    let sig_err = read_and_verify_floor_in_dir(dir.path(), false)
        .err()
        .expect("invalid signature must fail");
    assert!(
        sig_err.contains("signature verification failed"),
        "{sig_err}"
    );
}

#[test]
fn reconcile_lanes_preserves_active_ids_and_guards_empty_active_set() {
    let boot = current_boot_id().to_owned();
    let backend = FakeContainerBackend {
        kind: ContainerRuntimeKind::Docker,
        managed: vec![
            ManagedContainerInfo {
                id: "c-keep".into(),
                name: "waylode-lane-active".into(),
                runtime: ContainerRuntimeKind::Docker,
                lane_id: Some("lane-active".into()),
                boot_id: Some(boot.clone()),
                status: "running".into(),
            },
            ManagedContainerInfo {
                id: "c-orphan".into(),
                name: "waylode-lane-orphan".into(),
                runtime: ContainerRuntimeKind::Docker,
                lane_id: Some("lane-orphan".into()),
                boot_id: Some(boot),
                status: "exited".into(),
            },
        ],
        removed: Mutex::new(Vec::new()),
    };
    let backends: [&dyn ContainerBackend; 1] = [&backend];

    // Empty active_ids without confirm_empty=true must refuse before removing anything.
    let refused = reconcile_lanes_with_backends(&backends, Vec::new(), Some(false))
        .expect_err("empty active set without confirm_empty must refuse");
    assert!(refused.contains("empty active_lane_ids"), "{refused}");
    assert!(backend.removed.lock().unwrap().is_empty());

    // Populated active_ids keeps active lane and reaps orphan only.
    let report =
        reconcile_lanes_with_backends(&backends, vec!["lane-active".into()], None).unwrap();
    assert_eq!(report.kept, vec!["waylode-lane-active"]);
    assert_eq!(report.removed, vec!["waylode-lane-orphan"]);
    assert_eq!(*backend.removed.lock().unwrap(), vec!["c-orphan"]);

    // confirm_empty=true explicitly permits sweeping remaining managed containers.
    backend.removed.lock().unwrap().clear();
    let sweep = reconcile_lanes_with_backends(&backends, Vec::new(), Some(true)).unwrap();
    assert_eq!(
        sweep.removed,
        vec!["waylode-lane-active", "waylode-lane-orphan"]
    );
    assert_eq!(*backend.removed.lock().unwrap(), vec!["c-keep", "c-orphan"]);
}

#[test]
fn egress_audit_snapshot_returns_recorded_entries_with_clamped_limit() {
    let log = EgressAuditLog::default();
    log.record(EgressAuditEntry {
        timestamp_secs: 10,
        method: "CONNECT".into(),
        target_host: "api.anthropic.com".into(),
        target_origin: "https://api.anthropic.com".into(),
        decision: EgressDecision::Allowed,
        credential_injected: true,
        detail: "ok".into(),
    });
    log.record(EgressAuditEntry {
        timestamp_secs: 11,
        method: "GET".into(),
        target_host: "evil.example".into(),
        target_origin: "http://evil.example".into(),
        decision: EgressDecision::BlockedAllowlist,
        credential_injected: false,
        detail: "blocked".into(),
    });

    let one = egress_audit_snapshot(&log, Some(0));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].target_host, "evil.example");
    let all = egress_audit_snapshot(&log, Some(10));
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].target_host, "evil.example");
    assert_eq!(all[0].decision, EgressDecision::BlockedAllowlist);
    assert_eq!(all[1].target_host, "api.anthropic.com");

    // Also ensure global_egress_audit_log() responds cleanly to clamped snapshot bounds.
    assert!(egress_audit_snapshot(global_egress_audit_log(), Some(0)).len() <= 1024);
}
