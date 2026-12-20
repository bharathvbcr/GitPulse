// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration tests for Study 008 (`research-push-watchdog`).
//!
//! Runs with:
//! `cargo test --no-default-features --features research-push-watchdog --test research_push_watchdog`

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use waylode_lib::campaigns::dag::{
    CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
};
use waylode_lib::engine::agent_bus::{
    self, emit_watchdog_advisories, evaluate_lane_watchdog, read_messages,
    record_lane_watchdog_file_edit, record_lane_watchdog_heartbeat, record_lane_watchdog_retry,
    register_or_update_lane_with_owner, DEFAULT_MAX_HOPS, LANE_CLAIM_TTL_MS,
};
use waylode_lib::engine::research_push_watchdog::{
    check_advisory_hop_limit, evaluate_telemetry, require_runtime_flag, require_runtime_flag_value,
    CollisionPushCoordinator, LaneWatchdogTelemetry, PushCoordinatorConfig, PushTrigger,
    PushWatchdogError, WatchdogConfig, WatchdogFindingKind, DEFAULT_OSCILLATION_WINDOW,
    DEFAULT_STALE_HEARTBEAT_MS, ENV_FLAG,
};
use waylode_lib::procguard::LockedSpawn;

fn with_env_enabled<F: FnOnce()>(f: F) {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _flag = common::env::bind_env(&serial).set(ENV_FLAG, "1");
    f();
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_temp_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Waylode Test"]);
    git(dir.path(), &["config", "user.email", "test@waylode.dev"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/shared.rs"),
        "pub fn shared_value() -> i32 { 1 }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/other.rs"),
        "pub fn other_value() -> i32 { 2 }\n",
    )
    .unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "initial commit"]);
    let repo_str = dir.path().to_string_lossy().into_owned();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect temp repo");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, true)
        .expect("grant trust to ephemeral temp repo");
    dir
}

#[test]
fn env_flag_gating_blocks_when_unset_and_allows_when_one() {
    assert_eq!(
        require_runtime_flag_value(None),
        Err(PushWatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(
        require_runtime_flag_value(Some("0")),
        Err(PushWatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(require_runtime_flag_value(Some("1")), Ok(()));

    let serial = common::env::env_serial();
    let _guard = common::env::bind_env(&serial).remove(ENV_FLAG);
    assert!(matches!(
        require_runtime_flag(),
        Err(PushWatchdogError::RuntimeFlagDisabled { .. })
    ));

    let repo = init_temp_repo();
    let coord = CollisionPushCoordinator::new(
        repo.path().to_string_lossy().into_owned(),
        PushCoordinatorConfig::default(),
    );
    assert!(matches!(
        coord.poll_once(PushTrigger::Tick, 1_000),
        Err(PushWatchdogError::RuntimeFlagDisabled { .. })
    ));
}

#[test]
fn overlapping_file_edit_pushes_deduplicated_advisory_to_mailbox_within_5s() {
    with_env_enabled(|| {
        let repo_dir = init_temp_repo();
        let repo = repo_dir.path();
        let head_before = git(repo, &["rev-parse", "HEAD"]);

        let wt_parent = tempfile::tempdir().expect("wt parent");
        let wt_a = wt_parent.path().join("lane-a");
        let wt_b = wt_parent.path().join("lane-b");
        git(
            repo,
            &["worktree", "add", "-b", "agent/a", wt_a.to_str().unwrap()],
        );
        git(
            repo,
            &["worktree", "add", "-b", "agent/b", wt_b.to_str().unwrap()],
        );

        let sid_a = "11111111-1111-4111-8111-111111111101";
        let sid_b = "22222222-2222-4222-8222-222222222202";
        let repo_str = repo.to_string_lossy().into_owned();

        register_or_update_lane_with_owner(
            &repo_str,
            "claude:lane-a",
            "agent/a",
            Some(wt_a.to_str().unwrap()),
            &["src/".to_string()],
            &["src/shared.rs".to_string()],
            &["shared_value".to_string()],
            Some(std::process::id()),
            None,
            Some(sid_a),
        )
        .expect("register lane A");

        register_or_update_lane_with_owner(
            &repo_str,
            "claude:lane-b",
            "agent/b",
            Some(wt_b.to_str().unwrap()),
            &["src/".to_string()],
            &["src/shared.rs".to_string()],
            &["shared_value".to_string()],
            Some(std::process::id()),
            None,
            Some(sid_b),
        )
        .expect("register lane B");

        let mb_root = tempfile::tempdir().expect("mailbox root");
        let mb_dir = mb_root.path().join("agent-mailbox");
        let coord = CollisionPushCoordinator::new(
            repo_str.clone(),
            PushCoordinatorConfig {
                debounce_ms: 500,
                tick_interval_ms: 1_000,
                max_advisories_per_tick: 16,
                max_hops: DEFAULT_MAX_HOPS,
                mailbox_root: Some(mb_dir.clone()),
            },
        );

        let started = Instant::now();
        let first = coord
            .poll_once(PushTrigger::ClaimMutation, 10_000)
            .expect("first push poll");
        let elapsed = started.elapsed();

        assert!(
            elapsed.as_secs_f64() < 5.0,
            "advisory delivery must complete within 5s, took {:?}",
            elapsed
        );
        assert!(!first.debounced);
        assert!(first.conflicts_detected >= 1, "{first:?}");
        assert_eq!(first.advisories_pushed.len(), 2, "{first:?}");
        assert!(
            first.advisories_pushed.iter().all(|a| a.mailbox_deposited),
            "expected all advisories deposited in mailbox: {:?}",
            first.advisories_pushed
        );

        // Verify mailbox files exist with 0700/0600 permissions on Unix.
        let session_b_dir = mb_dir.join(sid_b);
        assert!(session_b_dir.is_dir(), "peer B mailbox dir must exist");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&session_b_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "mailbox session dir must be 0700");
        }
        let pending_b: Vec<_> = std::fs::read_dir(&session_b_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("p-"))
            .collect();
        assert_eq!(pending_b.len(), 1, "peer B must have 1 pending advisory");

        // Rapid poll inside debounce window is debounced.
        let debounced = coord
            .poll_once(PushTrigger::DirtyHeartbeat, 10_200)
            .expect("debounced poll");
        assert!(debounced.debounced);
        assert!(debounced.advisories_pushed.is_empty());

        // Poll after debounce window with unchanged fingerprint suppresses duplicates.
        let second = coord
            .poll_once(PushTrigger::Tick, 11_000)
            .expect("second push poll");
        assert!(!second.debounced);
        assert!(
            second.advisories_pushed.is_empty(),
            "unchanged conflict fingerprint must not repeat advisory: {second:?}"
        );
        assert!(second.duplicates_suppressed >= 1);

        // Mutating the claim changes the fingerprint and emits a fresh advisory.
        register_or_update_lane_with_owner(
            &repo_str,
            "claude:lane-b",
            "agent/b",
            Some(wt_b.to_str().unwrap()),
            &["src/".to_string()],
            &["src/shared.rs".to_string(), "src/other.rs".to_string()],
            &["shared_value".to_string()],
            Some(std::process::id()),
            None,
            Some(sid_b),
        )
        .expect("update lane B");
        register_or_update_lane_with_owner(
            &repo_str,
            "claude:lane-a",
            "agent/a",
            Some(wt_a.to_str().unwrap()),
            &["src/".to_string()],
            &["src/shared.rs".to_string(), "src/other.rs".to_string()],
            &["shared_value".to_string()],
            Some(std::process::id()),
            None,
            Some(sid_a),
        )
        .expect("update lane A");

        let third = coord
            .poll_once(PushTrigger::ClaimMutation, 12_000)
            .expect("third push poll after fingerprint change");
        assert_eq!(third.advisories_pushed.len(), 2, "{third:?}");

        // Zero mutations to working tree or Git refs.
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
        assert!(git(repo, &["status", "--porcelain"]).is_empty());
    });
}

#[test]
fn agent_bus_watchdog_detects_stale_heartbeat_retry_loop_oscillation_and_scope_drift() {
    with_env_enabled(|| {
        let repo_dir = init_temp_repo();
        let repo = repo_dir.path();
        let head_before = git(repo, &["rev-parse", "HEAD"]);
        let repo_str = repo.to_string_lossy().into_owned();

        let sid = "33333333-3333-4333-8333-333333333303";
        register_or_update_lane_with_owner(
            &repo_str,
            "claude:drifter",
            "main",
            Some(&repo_str),
            &["src/shared.rs".to_string()],
            &["src/shared.rs".to_string()],
            &[],
            Some(std::process::id()),
            None,
            Some(sid),
        )
        .expect("register lane");

        // 1. Inject 3 consecutive retries.
        record_lane_watchdog_retry(&repo_str, "claude:drifter", true, 1_000).unwrap();
        record_lane_watchdog_retry(&repo_str, "claude:drifter", true, 2_000).unwrap();
        record_lane_watchdog_retry(&repo_str, "claude:drifter", true, 3_000).unwrap();

        // 2. Inject alternating file-hash oscillation (A -> B -> A).
        record_lane_watchdog_file_edit(
            &repo_str,
            "claude:drifter",
            "src/shared.rs",
            "hash_a",
            4_000,
            DEFAULT_OSCILLATION_WINDOW,
        )
        .unwrap();
        record_lane_watchdog_file_edit(
            &repo_str,
            "claude:drifter",
            "src/shared.rs",
            "hash_b",
            5_000,
            DEFAULT_OSCILLATION_WINDOW,
        )
        .unwrap();
        record_lane_watchdog_file_edit(
            &repo_str,
            "claude:drifter",
            "src/shared.rs",
            "hash_a",
            6_000,
            DEFAULT_OSCILLATION_WINDOW,
        )
        .unwrap();

        // 3. Inject out-of-cone scope drift edit.
        record_lane_watchdog_file_edit(
            &repo_str,
            "claude:drifter",
            "src/other.rs",
            "hash_drift",
            7_000,
            DEFAULT_OSCILLATION_WINDOW,
        )
        .unwrap();

        // 4. Advance clock past 2 heartbeat windows (60s), far below 4h LANE_CLAIM_TTL_MS.
        let eval_now = 7_000 + DEFAULT_STALE_HEARTBEAT_MS + 1;
        assert!(eval_now < LANE_CLAIM_TTL_MS);

        let cfg = WatchdogConfig::default();
        let findings =
            evaluate_lane_watchdog(&repo_str, eval_now, &cfg).expect("evaluate watchdog");
        let kinds: BTreeSet<WatchdogFindingKind> = findings.iter().map(|f| f.kind).collect();
        assert!(
            kinds.contains(&WatchdogFindingKind::StaleHeartbeat),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::RetryLoop),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::EditOscillation),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::ScopeDrift),
            "{findings:?}"
        );

        // Emit advisories and verify deduplication on repeat emission.
        let mb_root = tempfile::tempdir().expect("mailbox root");
        let emitted =
            emit_watchdog_advisories(&repo_str, &findings, Some(mb_root.path())).expect("emit");
        assert_eq!(emitted, 4);
        let emitted_again = emit_watchdog_advisories(&repo_str, &findings, Some(mb_root.path()))
            .expect("emit again");
        assert_eq!(
            emitted_again, 0,
            "duplicate watchdog advisories must be suppressed"
        );

        let page = read_messages(&repo_str, Some("claude:drifter"), 0).expect("read bus");
        let wdog_msgs: Vec<_> = page
            .messages
            .iter()
            .filter(|m| m.kind == "watchdog_advisory")
            .collect();
        assert_eq!(wdog_msgs.len(), 4);

        // Fresh heartbeat + successful retry clears stale & retry findings.
        record_lane_watchdog_heartbeat(&repo_str, "claude:drifter", eval_now).unwrap();
        record_lane_watchdog_retry(&repo_str, "claude:drifter", false, eval_now + 10).unwrap();
        let after = evaluate_lane_watchdog(&repo_str, eval_now + 20, &cfg).unwrap();
        let after_kinds: BTreeSet<WatchdogFindingKind> = after.iter().map(|f| f.kind).collect();
        assert!(!after_kinds.contains(&WatchdogFindingKind::StaleHeartbeat));
        assert!(!after_kinds.contains(&WatchdogFindingKind::RetryLoop));

        assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
        assert!(git(repo, &["status", "--porcelain"]).is_empty());
    });
}

#[test]
fn campaign_dag_supervisor_watchdog_detects_all_four_modes_and_pauses_tripped_nodes() {
    with_env_enabled(|| {
        let mut author = CampaignNode::new("node-a", "task-1", vec![], "claude", NodeRole::Author);
        author.lease_scopes = vec!["src/allowed/".to_string()];
        let verifier = CampaignNode::new(
            "node-v",
            "task-verify",
            vec!["node-a".to_string()],
            "codex",
            NodeRole::Verifier,
        );
        let dag = CampaignDag {
            id: "camp-watchdog-008".to_string(),
            title: "Study 008 Watchdog DAG".to_string(),
            repo_path: "/tmp/non-mutating-repo".to_string(),
            base_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
            max_concurrency: 2,
            nodes: vec![author, verifier],
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };

        let mut sup = CampaignDagSupervisor::new(dag).expect("create supervisor");
        sup.start_node("node-a", 1_000).expect("start node-a");

        // Inject retry loop, oscillation, out-of-lease scope drift, and stale heartbeat.
        sup.record_node_retry("node-a", true, 2_000).unwrap();
        sup.record_node_retry("node-a", true, 3_000).unwrap();
        sup.record_node_retry("node-a", true, 4_000).unwrap();

        sup.record_node_file_edit("node-a", "src/allowed/mod.rs", "h1", 5_000, 6)
            .unwrap();
        sup.record_node_file_edit("node-a", "src/allowed/mod.rs", "h2", 6_000, 6)
            .unwrap();
        sup.record_node_file_edit("node-a", "src/allowed/mod.rs", "h1", 7_000, 6)
            .unwrap();
        sup.record_node_file_edit("node-a", "src/forbidden/secret.rs", "hx", 8_000, 6)
            .unwrap();

        let eval_now = 8_000 + DEFAULT_STALE_HEARTBEAT_MS + 5;
        let cfg = WatchdogConfig {
            pause_on_trip: true,
            ..WatchdogConfig::default()
        };
        let findings = sup
            .evaluate_watchdog(eval_now, &cfg)
            .expect("evaluate campaign watchdog");

        let kinds: BTreeSet<WatchdogFindingKind> = findings.iter().map(|f| f.kind).collect();
        assert!(
            kinds.contains(&WatchdogFindingKind::StaleHeartbeat),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::RetryLoop),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::EditOscillation),
            "{findings:?}"
        );
        assert!(
            kinds.contains(&WatchdogFindingKind::ScopeDrift),
            "{findings:?}"
        );

        assert!(sup.is_node_watchdog_paused("node-a"));
        let node_a = sup.dag.nodes.iter().find(|n| n.id == "node-a").unwrap();
        assert_eq!(node_a.status, NodeStatus::Blocked);
        assert!(node_a
            .error
            .as_deref()
            .is_some_and(|e| e.contains("watchdog paused node")));

        // Verify structured bulletin entries were posted.
        let bulletin = sup.controller.bulletin().entries();
        assert!(bulletin.iter().any(|e| e.kind == "watchdog_finding"));
        assert!(bulletin.iter().any(|e| e.kind == "watchdog_node_paused"));
    });
}

#[test]
fn advisory_hop_limit_enforces_default_max_hops() {
    assert_eq!(check_advisory_hop_limit(0, DEFAULT_MAX_HOPS), Ok(()));
    assert_eq!(
        check_advisory_hop_limit(DEFAULT_MAX_HOPS - 1, DEFAULT_MAX_HOPS),
        Ok(())
    );
    assert!(matches!(
        check_advisory_hop_limit(DEFAULT_MAX_HOPS, DEFAULT_MAX_HOPS),
        Err(PushWatchdogError::HopLimitExceeded {
            hop: DEFAULT_MAX_HOPS,
            max_hops: DEFAULT_MAX_HOPS,
        })
    ));
    // Pure telemetry evaluator determinism check (order-independent).
    let mut tel = LaneWatchdogTelemetry::new(100);
    tel.record_file_edit("src/a.rs", "h1", 200, 6);
    tel.record_file_edit("src/a.rs", "h2", 300, 6);
    tel.record_file_edit("src/a.rs", "h1", 400, 6);
    let f1 = evaluate_telemetry(
        "lane-x",
        &tel,
        &["src/".to_string()],
        500,
        &WatchdogConfig::default(),
    );
    let f2 = evaluate_telemetry(
        "lane-x",
        &tel,
        &["src/".to_string()],
        500,
        &WatchdogConfig::default(),
    );
    assert_eq!(f1, f2);
    assert_eq!(f1.len(), 1);
    assert_eq!(f1[0].kind, WatchdogFindingKind::EditOscillation);
    let _ = agent_bus::MAX_ACTIVE_LANES;
}
