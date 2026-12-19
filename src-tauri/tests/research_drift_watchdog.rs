// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration tests for Study 008 (`research-drift-watchdog`).
//!
//! Runs with:
//! `cargo test --no-default-features --features research-drift-watchdog --test research_drift_watchdog`

mod common;

use std::process::Command;
use std::sync::{Mutex, OnceLock};
use waylode_lib::campaigns::dag::{
    CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus, NodeWatchdogObservation,
};
use waylode_lib::engine::agent_bus;
use waylode_lib::engine::agent_bus::watchdog::{
    read_watchdog_bus_status, record_watchdog_observation, WatchdogObservation,
};
use waylode_lib::engine::research_drift_watchdog::{
    evaluate_lanes_sweep, require_runtime_flag_value, FileHashSample, LaneWatchdogInput,
    WatchdogAlertKind, WatchdogConfig, WatchdogError, ENV_FLAG,
};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    prev: Option<String>,
}

impl EnvGuard {
    fn set(val: Option<&str>) -> Self {
        let prev = std::env::var(ENV_FLAG).ok();
        match val {
            Some(v) => std::env::set_var(ENV_FLAG, v),
            None => std::env::remove_var(ENV_FLAG),
        }
        Self { prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(ENV_FLAG, v),
            None => std::env::remove_var(ENV_FLAG),
        }
    }
}

fn init_temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .status()
            .expect("git spawn");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Waylode Test"]);
    run(&["config", "user.email", "test@waylode.dev"]);
    std::fs::create_dir_all(dir.path().join("src/auth")).unwrap();
    std::fs::write(dir.path().join("src/auth/mod.rs"), "pub fn ok() {}\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "initial"]);
    common::trust_repo(dir.path());
    dir
}

fn git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git output");
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn runtime_flag_double_gate_refuses_execution_unless_set_to_one() {
    assert!(matches!(
        require_runtime_flag_value(None),
        Err(WatchdogError::RuntimeFlagDisabled { .. })
    ));
    assert!(matches!(
        require_runtime_flag_value(Some("0")),
        Err(WatchdogError::RuntimeFlagDisabled { .. })
    ));
    assert!(matches!(
        require_runtime_flag_value(Some("true")),
        Err(WatchdogError::RuntimeFlagDisabled { .. })
    ));
    assert!(require_runtime_flag_value(Some("1")).is_ok());

    let _guard_lock = env_lock().lock().unwrap();
    let _env = EnvGuard::set(None);
    let err = evaluate_lanes_sweep(&[], 100_000, &WatchdogConfig::default())
        .expect_err("must refuse when WAYLODE_RESEARCH_DRIFT_WATCHDOG is unset");
    assert!(matches!(err, WatchdogError::RuntimeFlagDisabled { .. }));
}

#[test]
fn agent_bus_watchdog_detects_all_four_failure_modes_and_preserves_git_state() {
    let _guard_lock = env_lock().lock().unwrap();
    let _env = EnvGuard::set(Some("1"));

    let repo_dir = init_temp_git_repo();
    let repo = repo_dir.path().to_str().unwrap();
    let refs_before = git_stdout(repo_dir.path(), &["show-ref"]);
    let status_before = git_stdout(repo_dir.path(), &["status", "--porcelain"]);

    // Register 4 lanes with sparse cones in claims.json.
    for (agent, branch, cone) in [
        ("agent-stale", "feat/stale", vec!["src/auth/".to_string()]),
        ("agent-retry", "feat/retry", vec!["src/auth/".to_string()]),
        ("agent-osc", "feat/osc", vec!["src/auth/".to_string()]),
        ("agent-drift", "feat/drift", vec!["src/auth/".to_string()]),
        ("agent-clean", "feat/clean", vec!["src/auth/".to_string()]),
    ] {
        agent_bus::register_or_update_lane(
            repo,
            agent,
            branch,
            Some(repo),
            &cone,
            &["src/auth/mod.rs".to_string()],
            &[],
        )
        .expect("register lane");
    }

    let now_ms = 1_000_000u64;

    // 1. Stale heartbeat (60s old -> caught well before 4-hour LANE_CLAIM_TTL_MS).
    record_watchdog_observation(
        repo,
        WatchdogObservation {
            agent_id: "agent-stale".into(),
            branch: Some("feat/stale".into()),
            heartbeat_ms: Some(now_ms - 60_000),
            ..Default::default()
        },
    )
    .expect("record stale");

    // 2. Retry loop (3 consecutive failing retries).
    record_watchdog_observation(
        repo,
        WatchdogObservation {
            agent_id: "agent-retry".into(),
            branch: Some("feat/retry".into()),
            heartbeat_ms: Some(now_ms - 5_000),
            consecutive_retries: Some(3),
            ..Default::default()
        },
    )
    .expect("record retry");

    // 3. Alternating file-hash oscillation (H1 -> H2 -> H1 -> H2).
    record_watchdog_observation(
        repo,
        WatchdogObservation {
            agent_id: "agent-osc".into(),
            branch: Some("feat/osc".into()),
            heartbeat_ms: Some(now_ms - 2_000),
            file_hash_samples: vec![
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "hash-a".into(),
                    observed_at_ms: now_ms - 40_000,
                },
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "hash-b".into(),
                    observed_at_ms: now_ms - 30_000,
                },
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "hash-a".into(),
                    observed_at_ms: now_ms - 20_000,
                },
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "hash-b".into(),
                    observed_at_ms: now_ms - 10_000,
                },
            ],
            touched_files: vec!["src/auth/mod.rs".into()],
            ..Default::default()
        },
    )
    .expect("record oscillation");

    // 4. Out-of-cone scope drift (edits src/billing/charge.rs outside src/auth/).
    record_watchdog_observation(
        repo,
        WatchdogObservation {
            agent_id: "agent-drift".into(),
            branch: Some("feat/drift".into()),
            heartbeat_ms: Some(now_ms - 1_000),
            touched_files: vec!["src/auth/mod.rs".into(), "src/billing/charge.rs".into()],
            ..Default::default()
        },
    )
    .expect("record drift");

    // 5. Healthy multi-step edit lane (must produce ZERO alerts).
    record_watchdog_observation(
        repo,
        WatchdogObservation {
            agent_id: "agent-clean".into(),
            branch: Some("feat/clean".into()),
            heartbeat_ms: Some(now_ms - 3_000),
            consecutive_retries: Some(1),
            file_hash_samples: vec![
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "step-1".into(),
                    observed_at_ms: now_ms - 30_000,
                },
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "step-2".into(),
                    observed_at_ms: now_ms - 20_000,
                },
                FileHashSample {
                    path: "src/auth/mod.rs".into(),
                    sha256: "step-3".into(),
                    observed_at_ms: now_ms - 10_000,
                },
            ],
            touched_files: vec!["src/auth/mod.rs".into()],
            ..Default::default()
        },
    )
    .expect("record clean");

    let report =
        read_watchdog_bus_status(repo, now_ms, &WatchdogConfig::default()).expect("bus status");
    assert_eq!(report.lanes_checked, 5);
    assert_eq!(report.flagged_lanes, 4, "clean lane must not be flagged");
    assert_eq!(report.counts_by_kind.get("stale_heartbeat"), Some(&1));
    assert_eq!(report.counts_by_kind.get("retry_loop"), Some(&1));
    assert_eq!(report.counts_by_kind.get("edit_oscillation"), Some(&1));
    assert_eq!(report.counts_by_kind.get("scope_drift"), Some(&1));
    assert!(
        report.alerts.iter().all(|a| a.subject_id != "agent-clean"),
        "healthy lane must have zero alerts"
    );

    // Local-first storage under <git-common-dir>/gitpulse/lanes/watchdog.json,
    // zero working-tree or Git-ref mutations.
    assert!(repo_dir
        .path()
        .join(".git/gitpulse/lanes/watchdog.json")
        .is_file());
    assert_eq!(git_stdout(repo_dir.path(), &["show-ref"]), refs_before);
    assert_eq!(
        git_stdout(repo_dir.path(), &["status", "--porcelain"]),
        status_before
    );
}

#[test]
fn campaign_dag_supervisor_watchdog_records_bulletin_alerts_and_supports_cancel() {
    let _guard_lock = env_lock().lock().unwrap();
    let _env = EnvGuard::set(Some("1"));

    let mut author_a = CampaignNode::new("node-a", "task-a", vec![], "claude", NodeRole::Author);
    author_a.lease_scopes = vec!["src/auth/".into()];
    let mut author_b = CampaignNode::new("node-b", "task-b", vec![], "codex", NodeRole::Author);
    author_b.lease_scopes = vec!["src/ui/".into()];
    let verifier = CampaignNode::new(
        "verify-1",
        "task-verify",
        vec!["node-a".into(), "node-b".into()],
        "claude",
        NodeRole::Verifier,
    );

    let dag = CampaignDag {
        id: "camp-watchdog-1".into(),
        title: "Watchdog Campaign".into(),
        repo_path: "/tmp/repo".into(),
        base_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        max_concurrency: 4,
        nodes: vec![author_a, author_b, verifier],
        created_at_ms: 10_000,
        updated_at_ms: 10_000,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("supervisor");
    sup.start_node("node-a", 20_000).expect("start node-a");
    sup.start_node("node-b", 20_000).expect("start node-b");

    // At t = 80_000 ms (60s after start):
    // - node-a has no fresh heartbeat (stale 60s) AND edited outside src/auth/ lease.
    // - node-b is healthy with fresh heartbeat and in-lease edits.
    let sweep = sup
        .sweep_watchdog(
            &[
                NodeWatchdogObservation {
                    node_id: "node-a".into(),
                    branch: Some("feat/node-a".into()),
                    last_heartbeat_ms: Some(20_000),
                    consecutive_retries: 0,
                    file_hash_history: vec![],
                    touched_files: vec!["src/auth/login.rs".into(), "src/payments/pay.rs".into()],
                    sparse_cone: vec![],
                },
                NodeWatchdogObservation {
                    node_id: "node-b".into(),
                    branch: Some("feat/node-b".into()),
                    last_heartbeat_ms: Some(75_000),
                    consecutive_retries: 0,
                    file_hash_history: vec![],
                    touched_files: vec!["src/ui/button.svelte".into()],
                    sparse_cone: vec![],
                },
            ],
            80_000,
            &WatchdogConfig::default(),
        )
        .expect("sweep_watchdog");

    assert_eq!(sweep.report.lanes_checked, 2);
    assert_eq!(sweep.report.flagged_lanes, 1);
    assert_eq!(sweep.bulletin_entries.len(), 2);
    assert!(sweep
        .report
        .alerts
        .iter()
        .any(|a| a.subject_id == "node-a" && a.kind == WatchdogAlertKind::StaleHeartbeat));
    assert!(sweep.report.alerts.iter().any(|a| a.subject_id == "node-a"
        && a.kind == WatchdogAlertKind::ScopeDrift
        && a.out_of_scope_paths == vec!["src/payments/pay.rs".to_string()]));
    assert!(sweep
        .bulletin_entries
        .iter()
        .all(|e| e.kind == "watchdog_alert"));
    sup.controller
        .bulletin()
        .verify_integrity()
        .expect("hash-chained bulletin integrity must hold after watchdog alerts");

    // Coordinator intervenes and cancels the drifting/stalled node.
    sup.cancel_node(
        "node-a",
        Some("watchdog: stale + scope drift".into()),
        81_000,
    )
    .expect("cancel node-a");
    let summary = sup.summary();
    assert_eq!(summary.cancelled, 1);
    assert_eq!(
        summary.blocked, 1,
        "downstream verifier must become Blocked"
    );
    assert_eq!(
        sup.dag
            .nodes
            .iter()
            .find(|n| n.id == "node-a")
            .unwrap()
            .status,
        NodeStatus::Cancelled
    );
}

#[test]
fn watchdog_sweep_at_100_concurrent_branches_completes_under_50ms_with_zero_false_positives() {
    let _guard_lock = env_lock().lock().unwrap();
    let _env = EnvGuard::set(Some("1"));

    let now_ms = 500_000u64;
    let mut inputs = Vec::with_capacity(100);
    for i in 0..100usize {
        let dir = format!("src/mod_{i:03}/");
        let file = format!("src/mod_{i:03}/lib.rs");
        // Normal multi-step edit progression (including an occasional single undo on every 10th branch).
        let mut history = vec![
            FileHashSample {
                path: file.clone(),
                sha256: format!("h1-{i}"),
                observed_at_ms: now_ms - 40_000,
            },
            FileHashSample {
                path: file.clone(),
                sha256: format!("h2-{i}"),
                observed_at_ms: now_ms - 30_000,
            },
            FileHashSample {
                path: file.clone(),
                sha256: format!("h3-{i}"),
                observed_at_ms: now_ms - 20_000,
            },
        ];
        if i % 10 == 0 {
            // Single intentional revert: must NOT trigger EditOscillation false positive.
            history.push(FileHashSample {
                path: file.clone(),
                sha256: format!("h2-{i}"),
                observed_at_ms: now_ms - 10_000,
            });
        }
        inputs.push(LaneWatchdogInput {
            subject_id: format!("lane-{i:03}"),
            branch: Some(format!("feat/branch-{i:03}")),
            last_heartbeat_ms: now_ms - (i as u64 % 45) * 1_000,
            consecutive_retries: (i % 3) as u32,
            file_hash_history: history,
            touched_files: vec![file],
            sparse_cone: vec![dir.clone()],
            lease_scopes: vec![dir],
        });
    }

    let report = evaluate_lanes_sweep(&inputs, now_ms, &WatchdogConfig::default())
        .expect("100-branch sweep");
    assert_eq!(report.lanes_checked, 100);
    assert_eq!(
        report.flagged_lanes, 0,
        "false-positive rate on 100 normal multi-step edit branches must be 0%"
    );
    assert!(
        report.elapsed_us < 50_000,
        "100-branch sweep took {} us, exceeding 50 ms budget",
        report.elapsed_us
    );
}
