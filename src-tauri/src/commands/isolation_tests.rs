// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::isolation::backend::{ContainerLaneStats, ContainerLaunchConfig, ManagedContainerInfo};
use crate::isolation::effective::{
    read_and_verify_floor_in_dir, unix_secs_now, verify_managed_paths_ownership,
    ENTERPRISE_FLOOR_FILE, ENTERPRISE_KEY_ID_FILE, ENTERPRISE_PUBKEY_FILE,
};
use crate::isolation::egress_proxy::EgressAuditLog;
use crate::isolation::egress_proxy::EgressDecision;
use crate::isolation::git_signing_broker::SigningAuditLog;
use crate::isolation::git_signing_broker::SigningDecision;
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

/// The confirmation for a change that must not ask: fails the test if shown.
fn never_asked(title: &str, message: &str) -> bool {
    panic!("no confirmation expected, got {title:?}: {message:?}")
}

fn answers_no(_title: &str, _message: &str) -> bool {
    false
}

fn answers_yes(_title: &str, _message: &str) -> bool {
    true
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
    let saved = set_isolation_policy_in_dir(dir.path(), strict.clone(), &never_asked).unwrap();
    assert_eq!(saved.saved_policy, strict);

    // Tightening changes (adding deny_read/deny_write) succeed without confirmation.
    let tighter = IsolationPolicy {
        deny_read: vec!["~/.ssh".into(), "~/.aws".into(), "~/.npmrc".into()],
        deny_write: vec![".git/hooks".into(), ".git/config".into()],
        ..strict.clone()
    };
    assert!(describe_policy_weakenings(&strict, &tighter).is_empty());
    set_isolation_policy_in_dir(dir.path(), tighter.clone(), &never_asked).unwrap();

    // Every weakening dimension MUST refuse unless the native confirmation says yes.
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
        assert!(
            !describe_policy_weakenings(&tighter, candidate).is_empty(),
            "{label}"
        );
        let err = set_isolation_policy_in_dir(dir.path(), candidate.clone(), &answers_no)
            .expect_err(&format!("{label} must refuse without confirmation"));
        assert!(
            err.contains("was not confirmed"),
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
    set_isolation_policy_in_dir(dir.path(), allowlist_base.clone(), &answers_yes).unwrap();
    let to_open = IsolationPolicy {
        egress: crate::isolation::policy::EgressPolicy {
            mode: EgressMode::Open,
            ..allowlist_base.egress.clone()
        },
        ..allowlist_base.clone()
    };
    let open_err = set_isolation_policy_in_dir(dir.path(), to_open.clone(), &answers_no)
        .expect_err("Allowlist -> Open must refuse without confirmation");
    assert!(
        open_err.contains("egress.mode allowlist -> open"),
        "{open_err}"
    );

    let confirmed = set_isolation_policy_in_dir(dir.path(), to_open.clone(), &answers_yes).unwrap();
    assert_eq!(confirmed.saved_policy.egress.mode, EgressMode::Open);
}

fn allowlist_policy() -> IsolationPolicy {
    IsolationPolicy {
        posture: IsolationPosture::Contained,
        egress: crate::isolation::policy::EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into()],
            deny_raw_ips: true,
            inject_credential_origins: vec!["https://api.anthropic.com".into()],
            credential_bindings: vec![crate::isolation::policy::CredentialBinding {
                env_var: "ANTHROPIC_API_KEY".into(),
                allowed_origins: vec!["https://api.anthropic.com".into()],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
        },
        writable_roots: vec!["/tmp/lane".into()],
        allow_devcontainer: false,
        ..IsolationPolicy::default()
    }
}

/// Each of these widens what a session may reach or consume, so each needs the
/// confirmation. On 6a040e3ab none of them did: the gate covered posture, egress
/// mode, removed deny entries and break-glass only.
#[test]
fn every_widening_field_is_a_weakening() {
    let base = allowlist_policy();
    let mut cases: Vec<(&str, IsolationPolicy)> = Vec::new();

    let mut p = base.clone();
    p.egress.allowed_domains.push("evil.example".into());
    cases.push(("an added allowed domain", p));

    let mut p = base.clone();
    p.egress
        .inject_credential_origins
        .push("http://evil.example".into());
    cases.push(("an added credential origin", p));

    let mut p = base.clone();
    p.egress.credential_bindings[0]
        .allowed_origins
        .push("http://evil.example".into());
    cases.push(("an altered credential binding", p));

    let mut p = base.clone();
    p.egress
        .credential_bindings
        .push(crate::isolation::policy::CredentialBinding {
            env_var: "GITHUB_TOKEN".into(),
            allowed_origins: vec!["https://api.github.com".into()],
            header_name: "authorization".into(),
            header_prefix: Some("Bearer ".into()),
        });
    cases.push(("an added credential binding", p));

    let mut p = base.clone();
    p.egress.deny_raw_ips = false;
    cases.push(("raw IPs allowed", p));

    let mut p = base.clone();
    p.writable_roots.push("/Users/someone".into());
    cases.push(("an added writable root", p));

    let mut p = base.clone();
    p.allow_devcontainer = true;
    cases.push(("devcontainers allowed", p));

    let mut p = base.clone();
    p.limits.memory_mib += 1024;
    cases.push(("a raised memory limit", p));

    let mut p = base.clone();
    p.limits.cpus += 1;
    cases.push(("a raised cpu limit", p));

    let mut p = base.clone();
    p.limits.pids_limit += 1;
    cases.push(("a raised pids limit", p));

    for (label, next) in &cases {
        assert!(
            !describe_policy_weakenings(&base, next).is_empty(),
            "{label} must need the confirmation"
        );
    }
}

/// Each switch about `.env` files and tokens asks when it is loosened, and
/// turning one on does not.
#[test]
fn loosening_the_env_and_token_switches_is_a_weakening() {
    let off = allowlist_policy();
    let on = IsolationPolicy {
        protect_repo_env: true,
        scrub_agent_credentials: true,
        ..off.clone()
    };
    assert_eq!(describe_policy_weakenings(&off, &on), Vec::<String>::new());
    assert_eq!(
        describe_policy_weakenings(&on, &off),
        [
            "let Contained sessions read .env files",
            "pass your tokens to Claude, Codex and Antigravity"
        ]
    );
    let excepted = IsolationPolicy {
        repo_env_readable: vec!["/work/app/.git".into()],
        ..on.clone()
    };
    assert_eq!(
        describe_policy_weakenings(&on, &excepted),
        ["let Contained sessions read .env files in /work/app/.git"]
    );
    assert!(describe_policy_weakenings(&excepted, &on).is_empty());
}

/// Narrowing changes save without asking.
#[test]
fn every_narrowing_change_saves_without_asking() {
    let base = allowlist_policy();
    let mut cases: Vec<(&str, IsolationPolicy)> = Vec::new();

    let mut p = base.clone();
    p.egress.allowed_domains.clear();
    cases.push(("a removed allowed domain", p));

    let mut p = base.clone();
    p.egress.inject_credential_origins.clear();
    p.egress.credential_bindings.clear();
    cases.push(("removed credential origins and bindings", p));

    let mut p = base.clone();
    p.writable_roots.clear();
    cases.push(("a removed writable root", p));

    let mut p = base.clone();
    p.limits.memory_mib -= 1024;
    p.limits.cpus -= 1;
    p.limits.pids_limit -= 1;
    cases.push(("lowered limits", p));

    let mut p = base.clone();
    p.posture = IsolationPosture::Container;
    p.egress.mode = EgressMode::DenyAll;
    cases.push(("a stronger posture and egress", p));

    for (label, next) in &cases {
        assert_eq!(
            describe_policy_weakenings(&base, next),
            Vec::<String>::new(),
            "{label}"
        );
    }
}

/// The yes that saves a weakening is the native dialog's, never a value the
/// caller passes: a refused dialog leaves the saved policy as it was, and a
/// change that weakens nothing never opens one.
#[test]
fn a_weakening_saves_only_after_the_native_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let base = allowlist_policy();
    set_isolation_policy_in_dir(dir.path(), base.clone(), &answers_yes).unwrap();

    let mut widened = base.clone();
    widened.egress.allowed_domains.push("evil.example".into());

    let asked = std::cell::RefCell::new(Vec::<(String, String)>::new());
    let refuse = |title: &str, message: &str| {
        asked
            .borrow_mut()
            .push((title.to_owned(), message.to_owned()));
        false
    };
    let err = set_isolation_policy_in_dir(dir.path(), widened.clone(), &refuse).unwrap_err();
    assert!(err.contains("was not confirmed"), "{err}");
    assert_eq!(load_policy(dir.path()).unwrap(), base);
    let prompts = asked.borrow();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].1.contains("evil.example"), "{:?}", prompts[0]);
    drop(prompts);

    let saved = set_isolation_policy_in_dir(dir.path(), widened.clone(), &answers_yes).unwrap();
    assert_eq!(saved.saved_policy, widened);

    let mut narrowed = widened.clone();
    narrowed
        .egress
        .allowed_domains
        .retain(|d| d != "evil.example");
    set_isolation_policy_in_dir(dir.path(), narrowed, &never_asked).unwrap();
}

/// The entries come from the web view, so the dialog text is bounded: a flood
/// of long entries, or control characters that reshape the text, cannot push
/// the real change out of sight.
#[test]
fn the_confirmation_text_is_bounded_and_printable() {
    let dir = tempfile::tempdir().unwrap();
    let base = allowlist_policy();
    set_isolation_policy_in_dir(dir.path(), base.clone(), &answers_yes).unwrap();

    let mut flooded = base.clone();
    flooded.posture = IsolationPosture::Native;
    for i in 0..500 {
        flooded
            .egress
            .allowed_domains
            .push(format!("d{i}.example\n\u{1b}[2J{}", "x".repeat(1000)));
    }
    let shown = std::cell::RefCell::new(String::new());
    let record = |_title: &str, message: &str| {
        *shown.borrow_mut() = message.to_owned();
        false
    };
    set_isolation_policy_in_dir(dir.path(), flooded, &record).unwrap_err();
    let message = shown.borrow();
    assert!(message.len() < 4096, "message is {} bytes", message.len());
    assert!(
        message.contains("posture contained -> native"),
        "the posture change must stay visible: {message}"
    );
    assert!(
        !message.chars().any(|c| c == '\u{1b}'),
        "control characters must not reach the dialog"
    );
    assert!(
        message.contains("more"),
        "the overflow must be counted: {message}"
    );
}

#[test]
fn enforce_floor_verifies_ed25519_key_id_and_trust_levels() {
    // The floor names `~/.ssh`, and other tests replace HOME.
    let _env = crate::test_support::env::env_serial();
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

    let one = log.snapshot(audit_limit(Some(0)));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].target_host, "evil.example");
    let all = log.snapshot(audit_limit(Some(10)));
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].target_host, "evil.example");
    assert_eq!(all[0].decision, EgressDecision::BlockedAllowlist);
    assert_eq!(all[1].target_host, "api.anthropic.com");
}

#[test]
fn signing_audit_snapshot_returns_recorded_entries_with_clamped_limit() {
    let log = SigningAuditLog::new(2048);
    for n in 0..1100 {
        log.record(SigningAuditEntry {
            timestamp_secs: n,
            lane_id: format!("lane-{n}"),
            repo_root: "/repo".into(),
            object_kind: "commit".into(),
            format: "ssh".into(),
            decision: SigningDecision::RejectedRepoMismatch,
            detail: "another repository".into(),
        });
    }

    let one = log.snapshot(audit_limit(Some(0)));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].lane_id, "lane-1099");
    assert_eq!(one[0].decision, SigningDecision::RejectedRepoMismatch);
    assert_eq!(log.snapshot(audit_limit(None)).len(), 100);
    assert_eq!(log.snapshot(audit_limit(Some(usize::MAX))).len(), 1024);
}

#[cfg(unix)]
#[test]
fn signing_log_command_reads_the_log_the_broker_writes() {
    let lane = "lane-signing-log-command-test";
    global_signing_audit_log().record(SigningAuditEntry {
        timestamp_secs: 1,
        lane_id: lane.into(),
        repo_root: "/repo".into(),
        object_kind: "commit".into(),
        format: "ssh".into(),
        decision: SigningDecision::Signed,
        detail: "ok".into(),
    });
    // Asked over the socket, where the sessions' brokers write on Unix.
    let sessions = TerminalSessions::default();
    let hosted = sessions.hosted_isolation_audit(1024).expect("host log");
    assert!(hosted.signing.iter().any(|entry| entry.lane_id == lane));
    let entries = isolation_audit(&sessions, Some(1024))
        .expect("signing log")
        .signing;
    assert!(entries.iter().any(|entry| entry.lane_id == lane));
}

/// `strict` from the caller may tighten the policy's choice, never loosen it.
#[test]
fn audit_devcontainer_caller_cannot_relax_the_policy() {
    use crate::isolation::devcontainer::FindingSeverity;
    use crate::procguard::LockedSpawn as _;

    let repo = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(repo.path())
        .output_locked()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // Blocked under strict, a warning without it.
    std::fs::write(
        repo.path().join(".devcontainer.json"),
        r#"{ "image": "ubuntu:24.04", "onCreateCommand": "true" }"#,
    )
    .unwrap();
    crate::test_support::trust_repo(repo.path());

    let blocks = |strict: Option<bool>, break_glass: bool| {
        let policy = IsolationPolicy {
            break_glass_devcontainer: break_glass,
            ..IsolationPolicy::default()
        };
        let audit =
            audit_devcontainer_for_repo(repo.path().to_str().unwrap(), strict, &policy).unwrap();
        audit
            .findings
            .iter()
            .any(|finding| finding.severity == FindingSeverity::Block)
    };
    assert!(blocks(None, false));
    assert!(blocks(Some(true), false));
    assert!(blocks(Some(false), false), "the caller relaxed the policy");
    assert!(!blocks(None, true));
    assert!(!blocks(Some(false), true));
    assert!(blocks(Some(true), true));
}

#[test]
fn audit_devcontainer_for_repo_requires_validated_trusted_repository() {
    let policy = IsolationPolicy::default();

    // Empty path is rejected.
    let err = audit_devcontainer_for_repo("   ", Some(true), &policy)
        .expect_err("empty repo_path must be rejected");
    assert!(err.message().contains("must not be empty"), "{err:?}");

    // Relative path is rejected by validate_repo.
    let err = audit_devcontainer_for_repo("relative/repo", Some(true), &policy)
        .expect_err("relative repo_path must be rejected");
    assert!(err.message().contains("absolute"), "{err:?}");

    // Non-Git directory is rejected even if it contains a devcontainer.json.
    let non_git = tempfile::tempdir().unwrap();
    std::fs::write(
        non_git.path().join(".devcontainer.json"),
        r#"{ "image": "ubuntu:24.04" }"#,
    )
    .unwrap();
    let err = audit_devcontainer_for_repo(non_git.path().to_str().unwrap(), Some(true), &policy)
        .expect_err("non-Git directory must be rejected");
    assert!(err.message().contains("Not a Git repository"), "{err:?}");

    // Untrusted Git repository is rejected by repository trust.
    let untrusted = tempfile::tempdir().unwrap();
    let git_dir = untrusted.path().join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs").join("heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        untrusted.path().join(".devcontainer.json"),
        r#"{ "image": "ubuntu:24.04" }"#,
    )
    .unwrap();
    let err = audit_devcontainer_for_repo(untrusted.path().to_str().unwrap(), Some(true), &policy)
        .expect_err("untrusted Git repository must be rejected");
    assert!(
        err.message().contains(crate::repository_trust::REQUIRED),
        "{err:?}"
    );
}

/// A made-up key id, in two parts so that a secret scan does not take it for one.
#[cfg(unix)]
const TEST_KEY_ID: &str = concat!("ABCDEF12", "34567890");

/// A policy that signs with a fake `gpg` in `dir`.
#[cfg(unix)]
fn signing_policy(dir: &Path) -> (std::path::PathBuf, IsolationPolicy) {
    use std::os::unix::fs::PermissionsExt as _;
    let gpg = dir.canonicalize().unwrap().join("gpg");
    std::fs::write(&gpg, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&gpg, std::fs::Permissions::from_mode(0o755)).unwrap();
    let policy = IsolationPolicy {
        scoped_git_signing: true,
        host_signing_profile: Some(crate::isolation::policy::HostSigningProfile {
            format: crate::isolation::policy::SigningFormat::OpenPgp,
            signing_key: TEST_KEY_ID.to_owned(),
            program: Some(gpg.to_string_lossy().into_owned()),
            program_sha256: None,
        }),
        ..IsolationPolicy::default()
    };
    (gpg, policy)
}

#[cfg(unix)]
#[test]
fn signing_is_confirmed_with_the_program_key_and_format_and_saved_as_shown() {
    let config = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let (gpg, policy) = signing_policy(bin.path());

    assert!(set_isolation_policy_in_dir(config.path(), policy.clone(), &answers_no).is_err());
    assert_eq!(
        load_policy(config.path()).unwrap(),
        IsolationPolicy::default()
    );

    let asked = Mutex::new(Vec::new());
    let yes = |title: &str, message: &str| {
        asked
            .lock()
            .unwrap()
            .push((title.to_owned(), message.to_owned()));
        true
    };
    let mut flooded = policy;
    flooded.writable_roots = (0..40).map(|i| format!("/srv/{i}")).collect();
    set_isolation_policy_in_dir(config.path(), flooded, &yes).unwrap();

    let asked = asked.into_inner().unwrap();
    assert_eq!(asked.len(), 2, "{asked:?}");
    for expected in [
        format!("Program: {}\n", gpg.display()),
        format!("Key: {TEST_KEY_ID}\n"),
        "Format: openpgp\n".to_owned(),
    ] {
        assert!(asked[0].1.contains(&expected), "{}", asked[0].1);
    }
    let saved = load_policy(config.path()).unwrap();
    assert!(saved.host_signing_profile.unwrap().program_sha256.is_some());
}

#[cfg(unix)]
#[test]
fn a_swapped_program_is_adopted_only_after_it_is_confirmed_again() {
    let config = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let (gpg, policy) = signing_policy(bin.path());
    set_isolation_policy_in_dir(config.path(), policy.clone(), &|_, _| true).unwrap();
    let confirmed = load_policy(config.path()).unwrap();

    std::fs::write(&gpg, "#!/bin/sh\nexit 1\n").unwrap();
    // Saving something else neither asks nor adopts the new program.
    let tighter = IsolationPolicy {
        deny_read: vec!["~/.aws".into()],
        ..confirmed.clone()
    };
    set_isolation_policy_in_dir(config.path(), tighter, &never_asked).unwrap();
    assert_eq!(
        load_policy(config.path()).unwrap().host_signing_profile,
        confirmed.host_signing_profile
    );

    // Choosing it again asks again.
    assert!(set_isolation_policy_in_dir(config.path(), policy, &answers_no).is_err());
}
