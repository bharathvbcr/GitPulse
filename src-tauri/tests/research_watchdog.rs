// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration and regression tests for Study 008 consolidated research watchdog
//! (`research-watchdog` Cargo feature + `WAYLODE_RESEARCH_WATCHDOG=1`).
//!
//! Read-only detection is in every build and is tested there, in the library; here it is tested
//! that reading needs no switch while everything that writes still does.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::campaigns::dag::{
    CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
};
use waylode_lib::engine::agent_bus::watchdog::{
    self, WatchdogObservation, WatchdogStore, WATCHDOG_FILE, WATCHDOG_SCHEMA_VERSION,
};
use waylode_lib::engine::agent_bus::{
    read_messages, register_or_update_lane, upsert_peer, PeerUpsert, DEFAULT_MAX_HOPS,
};
use waylode_lib::engine::research_watchdog::{
    check_advisory_hop_limit, evaluate_telemetry, is_collision_push_enabled,
    is_hash_sequence_oscillating, is_runtime_flag_enabled, require_collision_push_values,
    require_runtime_flag_value, CollisionPushCoordinator, LaneWatchdogTelemetry,
    PushCoordinatorConfig, PushTrigger, WatchdogConfig, WatchdogError, WatchdogFindingKind,
    ENV_FLAG, MAX_ADVISORY_HOPS, PUSH_DISABLE_ENV_FLAG,
};
use waylode_lib::procguard::LockedSpawn;

fn init_git_repo(dir: &Path) {
    common::run_git(dir, &["init", "-b", "main"]);
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(dir.join("src/lib.rs"), "pub fn init() -> u32 { 1 }\n").expect("write lib.rs");
    common::run_git(dir, &["add", "."]);
    common::run_git(dir, &["commit", "-m", "initial commit"]);
}

fn init_untrusted_git_repo(dir: &Path) {
    let output = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("git init");
    assert!(output.status.success());
    fs::write(dir.join("README.md"), "# untrusted\n").expect("write readme");
    for args in [
        vec!["config", "--local", "user.name", "Test User"],
        vec!["config", "--local", "user.email", "test@example.com"],
        vec!["add", "."],
        vec!["commit", "-m", "initial"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(dir)
            .output_locked()
            .expect("git cmd");
        assert!(out.status.success());
    }
}

fn git_head_oid(dir: &Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output_locked()
        .expect("rev-parse");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_status_porcelain(dir: &Path) -> String {
    let out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir)
        .output_locked()
        .expect("git status");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn lanes_dir(repo: &Path) -> PathBuf {
    repo.join(".git").join("gitpulse").join("lanes")
}

#[test]
fn runtime_double_gate_and_push_disable_sub_toggle() {
    common::unmetered_spawns();

    // Pure helpers
    assert_eq!(
        require_runtime_flag_value(None),
        Err(WatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(
        require_runtime_flag_value(Some("0")),
        Err(WatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert!(require_runtime_flag_value(Some("1")).is_ok());

    assert!(require_collision_push_values(Some("1"), None).is_ok());
    assert!(require_collision_push_values(Some("1"), Some("0")).is_ok());
    assert_eq!(
        require_collision_push_values(Some("1"), Some("1")),
        Err(WatchdogError::CollisionPushDisabled {
            env_var: PUSH_DISABLE_ENV_FLAG.to_string(),
        })
    );
    assert_eq!(
        require_collision_push_values(None, Some("1")),
        Err(WatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );

    // Live env checks with hermetic guard
    let serial = common::env::env_serial();
    let _env_off = common::env::bind_env(&serial)
        .remove(ENV_FLAG)
        .remove(PUSH_DISABLE_ENV_FLAG);
    assert!(!is_runtime_flag_enabled());
    assert!(!is_collision_push_enabled());

    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();

    // Every writer is refused when WAYLODE_RESEARCH_WATCHDOG is unset.
    let refused = |result: Result<(), WatchdogError>| {
        assert!(
            matches!(result, Err(WatchdogError::RuntimeFlagDisabled { .. })),
            "{result:?}"
        );
    };
    refused(watchdog::record_heartbeat(repo_str, "agent-a", 1_000));
    refused(watchdog::record_retry(repo_str, "agent-a", true, 1_000));
    refused(watchdog::record_file_edit(
        repo_str, "agent-a", "src/a.rs", "h1", 1_000, 8,
    ));
    refused(
        watchdog::record_observation(
            repo_str,
            WatchdogObservation {
                agent_id: "agent-a".into(),
                ..WatchdogObservation::default()
            },
        )
        .map(|_| ()),
    );
    refused(watchdog::emit_advisories(repo_str, &[], None).map(|_| ()));
    // Reading is not, and it writes nothing.
    let status = watchdog::read_status(repo_str, 1_000, &WatchdogConfig::default())
        .expect("reading needs no switch");
    assert_eq!(status.lanes_checked, 0);
    assert!(!lanes_dir(tmp.path()).join(WATCHDOG_FILE).exists());
    let coord = CollisionPushCoordinator::new(repo_str, PushCoordinatorConfig::default());
    assert!(matches!(
        coord.poll_once(PushTrigger::Tick, 1_000),
        Err(WatchdogError::RuntimeFlagDisabled { .. })
    ));

    // With WAYLODE_RESEARCH_WATCHDOG=1 and WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1,
    // drift watchdog works while collision push refuses with CollisionPushDisabled.
    drop(_env_off);
    let _env_drift_only = common::env::bind_env(&serial)
        .set(ENV_FLAG, "1")
        .set(PUSH_DISABLE_ENV_FLAG, "1");
    assert!(is_runtime_flag_enabled());
    assert!(!is_collision_push_enabled());

    watchdog::record_heartbeat(repo_str, "agent-a", 2_000).expect("drift heartbeat allowed");
    let status = watchdog::read_status(repo_str, 2_000, &WatchdogConfig::default())
        .expect("drift read_status allowed");
    assert_eq!(status.lanes_checked, 1);

    assert!(matches!(
        coord.poll_once(PushTrigger::Tick, 2_000),
        Err(WatchdogError::CollisionPushDisabled { .. })
    ));
}

#[test]
fn oscillation_is_revert_safe_and_flags_true_thrashing() {
    // Single intentional revert: A -> B -> A must produce 0 findings.
    assert!(
        !is_hash_sequence_oscillating(&["hash_a", "hash_b", "hash_a"], 8, 2),
        "single revert A->B->A must not trigger oscillation"
    );

    // Consecutive duplicate saves on top of a single revert: A -> A -> B -> B -> A.
    assert!(
        !is_hash_sequence_oscillating(&["hash_a", "hash_a", "hash_b", "hash_b", "hash_a"], 8, 2),
        "duplicate saves during a single revert must not trigger oscillation"
    );

    // True oscillation: A -> B -> A -> B must trigger EditOscillation.
    let mut tel = LaneWatchdogTelemetry::new(100);
    tel.record_file_edit("src/lib.rs", "hash_a", 100, 8);
    tel.record_file_edit("src/lib.rs", "hash_b", 200, 8);
    tel.record_file_edit("src/lib.rs", "hash_a", 300, 8);

    let sparse = vec!["src/".to_string()];
    let findings_revert = evaluate_telemetry(
        "agent-revert",
        Some("feat/revert"),
        &tel,
        &sparse,
        &[],
        350,
        &WatchdogConfig::default(),
    );
    assert!(
        findings_revert
            .iter()
            .all(|f| f.kind != WatchdogFindingKind::EditOscillation),
        "A->B->A must produce 0 EditOscillation findings, got {findings_revert:?}"
    );

    tel.record_file_edit("src/lib.rs", "hash_b", 400, 8);
    let findings_osc = evaluate_telemetry(
        "agent-osc",
        Some("feat/osc"),
        &tel,
        &sparse,
        &[],
        450,
        &WatchdogConfig::default(),
    );
    assert!(
        findings_osc
            .iter()
            .any(|f| f.kind == WatchdogFindingKind::EditOscillation),
        "A->B->A->B must trigger EditOscillation, got {findings_osc:?}"
    );
}

#[test]
fn watchdog_json_legacy_migration_and_atomic_v2_upgrade() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial)
        .set(ENV_FLAG, "1")
        .remove(PUSH_DISABLE_ENV_FLAG);

    // 1. Legacy PR #2099 array format
    let legacy_2099 = br#"{
        "lanes": [
            {
                "agent_id": "agent-2099",
                "branch": "feat/drift",
                "last_heartbeat_ms": 1000,
                "consecutive_retries": 4,
                "touched_files": ["src/app.rs", "docs/notes.md"],
                "file_hash_history": [
                    {"path": "src/app.rs", "sha256": "h1", "observed_at_ms": 100},
                    {"path": "src/app.rs", "sha256": "h2", "observed_at_ms": 200},
                    {"path": "src/app.rs", "sha256": "h1", "observed_at_ms": 300},
                    {"path": "src/app.rs", "sha256": "h2", "observed_at_ms": 400}
                ]
            }
        ]
    }"#;
    let store_2099 = watchdog::load_store_from_bytes(legacy_2099);
    assert_eq!(store_2099.schema_version, WATCHDOG_SCHEMA_VERSION);
    let lane_2099 = store_2099
        .lanes
        .get("agent-2099")
        .expect("migrated 2099 lane");
    assert_eq!(lane_2099.consecutive_retries, 4);
    assert_eq!(lane_2099.file_hash_history["src/app.rs"].len(), 4);

    // 2. Legacy PR #2093 map format with raw string hash history + emitted_fingerprints
    let legacy_2093 = br#"{
        "lanes": {
            "agent-2093": {
                "last_heartbeat_ms": 2000,
                "consecutive_retries": 3,
                "touched_files": ["src/main.rs"],
                "file_hash_history": {
                    "src/main.rs": ["aaa", "bbb", "aaa", "bbb"]
                }
            }
        },
        "emitted_fingerprints": {
            "agent-2093|retry_loop": 1999
        }
    }"#;
    let store_2093 = watchdog::load_store_from_bytes(legacy_2093);
    assert_eq!(store_2093.schema_version, WATCHDOG_SCHEMA_VERSION);
    assert_eq!(
        store_2093.emitted_fingerprints.get("agent-2093|retry_loop"),
        Some(&1999)
    );
    let lane_2093 = store_2093
        .lanes
        .get("agent-2093")
        .expect("migrated 2093 lane");
    assert_eq!(lane_2093.file_hash_history["src/main.rs"].len(), 4);

    // 3. Corrupt JSON falls back cleanly to empty v2 default
    let corrupt = watchdog::load_store_from_bytes(b"{not valid json!!!");
    assert_eq!(corrupt.schema_version, WATCHDOG_SCHEMA_VERSION);
    assert!(corrupt.lanes.is_empty());

    // 4. End-to-end on-disk migration from legacy PR #2099 -> read_status -> write upgrades to v2 (0600)
    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let ldir = lanes_dir(tmp.path());
    fs::create_dir_all(&ldir).expect("create lanes dir");
    let wd_path = ldir.join(WATCHDOG_FILE);
    fs::write(&wd_path, legacy_2099).expect("seed legacy 2099 watchdog.json");

    // read_status succeeds on legacy file without mutating it
    let report = watchdog::read_status(repo_str, 2_000, &WatchdogConfig::default())
        .expect("read_status on legacy 2099");
    assert_eq!(report.lanes_checked, 1);
    assert!(report
        .findings
        .iter()
        .any(|f| f.kind == WatchdogFindingKind::RetryLoop));
    assert!(report
        .findings
        .iter()
        .any(|f| f.kind == WatchdogFindingKind::EditOscillation));

    // Recording a new observation atomically rewrites watchdog.json as canonical v2
    watchdog::record_observation(
        repo_str,
        WatchdogObservation {
            agent_id: "agent-new".into(),
            branch: Some("feat/new".into()),
            heartbeat_ms: Some(2_500),
            consecutive_retries: Some(0),
            file_hash_samples: vec![],
            touched_files: vec!["src/lib.rs".into()],
            lease_scopes: Some(vec!["src/".into()]),
        },
    )
    .expect("record_observation");

    let upgraded: WatchdogStore =
        serde_json::from_slice(&fs::read(&wd_path).expect("read upgraded")).expect("parse v2 json");
    assert_eq!(upgraded.schema_version, WATCHDOG_SCHEMA_VERSION);
    assert!(upgraded.lanes.contains_key("agent-2099"));
    assert!(upgraded.lanes.contains_key("agent-new"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&wd_path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "watchdog.json must be 0600, got {:o}", mode);
    }

    // Overwrite with legacy PR #2093 format and emit advisories — no deserialization errors.
    fs::write(&wd_path, legacy_2093).expect("seed legacy 2093 watchdog.json");
    let emitted_report = watchdog::read_status(repo_str, 5_000, &WatchdogConfig::default())
        .expect("read_status on legacy 2093");
    assert!(!emitted_report.findings.is_empty());
    let count = watchdog::emit_advisories(repo_str, &emitted_report.findings, None)
        .expect("emit_advisories on legacy 2093");
    assert!(count >= 1);
}

#[test]
fn campaign_dag_supervisor_unified_watchdog_pause_and_resume() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set(ENV_FLAG, "1");

    let mut worker_a = CampaignNode::new("worker-a", "task-a", vec![], "claude", NodeRole::Author);
    worker_a.lease_scopes = vec!["src/auth/".into()];
    let mut worker_b = CampaignNode::new("worker-b", "task-b", vec![], "codex", NodeRole::Author);
    worker_b.lease_scopes = vec!["src/ui/".into()];

    let dag = CampaignDag {
        id: "camp-wd".into(),
        title: "Watchdog Campaign".into(),
        repo_path: "/tmp/repo".into(),
        base_oid: "1111111111111111111111111111111111111111".into(),
        max_concurrency: 2,
        nodes: vec![worker_a, worker_b],
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };

    let mut sup = CampaignDagSupervisor::new(dag).expect("valid supervisor");
    sup.start_node("worker-a", 1_000).expect("start a");
    sup.start_node("worker-b", 1_000).expect("start b");

    sup.record_node_heartbeat("worker-a", 1_000).expect("hb a");
    sup.record_node_retry("worker-a", true, 1_100)
        .expect("retry 1");
    sup.record_node_retry("worker-a", true, 1_200)
        .expect("retry 2");
    sup.record_node_retry("worker-a", true, 1_300)
        .expect("retry 3");
    sup.record_node_file_edit("worker-a", "src/payments/billing.rs", "h1", 1_350, 8)
        .expect("out of scope edit");

    // Sweep with pause_on_trip = true
    let cfg = WatchdogConfig {
        pause_on_trip: true,
        ..WatchdogConfig::default()
    };
    let sweep = sup.sweep_watchdog(1_500, &cfg).expect("sweep_watchdog");
    assert_eq!(sweep.paused_nodes, vec!["worker-a".to_string()]);
    assert!(sup.is_node_watchdog_paused("worker-a"));
    assert!(!sup.is_node_watchdog_paused("worker-b"));
    assert_eq!(
        sup.dag
            .nodes
            .iter()
            .find(|n| n.id == "worker-a")
            .unwrap()
            .status,
        NodeStatus::Blocked
    );

    // Bulletin records watchdog_finding + watchdog_node_paused
    let kinds: Vec<&str> = sweep
        .bulletin_entries
        .iter()
        .map(|e| e.kind.as_str())
        .collect();
    assert!(kinds.contains(&"watchdog_finding"));
    assert!(kinds.contains(&"watchdog_node_paused"));

    // Resume paused node: re-acquires lease, resets retries, transitions back to Running
    let resumed = sup
        .resume_watchdog_paused_node("worker-a", 2_000)
        .expect("resume worker-a");
    assert_eq!(resumed.kind, "watchdog_node_resumed");
    assert!(!sup.is_node_watchdog_paused("worker-a"));
    assert_eq!(
        sup.dag
            .nodes
            .iter()
            .find(|n| n.id == "worker-a")
            .unwrap()
            .status,
        NodeStatus::Running
    );
}

#[test]
fn push_coordinator_dedup_hop_limit_trust_and_zero_git_mutations() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial)
        .set(ENV_FLAG, "1")
        .remove(PUSH_DISABLE_ENV_FLAG);

    // Hop limit enforcement pinned to DEFAULT_MAX_HOPS = 6
    assert_eq!(MAX_ADVISORY_HOPS, DEFAULT_MAX_HOPS);
    assert_eq!(DEFAULT_MAX_HOPS, 6);
    assert!(check_advisory_hop_limit(5, DEFAULT_MAX_HOPS).is_ok());
    assert!(matches!(
        check_advisory_hop_limit(6, DEFAULT_MAX_HOPS),
        Err(WatchdogError::HopLimitExceeded {
            hop: 6,
            max_hops: 6
        })
    ));

    // Untrusted repo is rejected fail-closed
    let untrusted = TempDir::new().expect("untrusted tmp");
    init_untrusted_git_repo(untrusted.path());
    let untrusted_coord = CollisionPushCoordinator::new(
        untrusted.path().to_str().unwrap(),
        PushCoordinatorConfig::default(),
    );
    assert!(
        untrusted_coord.poll_once(PushTrigger::Tick, 1_000).is_err(),
        "untrusted repository must be rejected"
    );

    // Trusted repo with overlapping claims
    let tmp = TempDir::new().expect("trusted tmp");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let head_before = git_head_oid(tmp.path());

    upsert_peer(
        repo_str,
        PeerUpsert {
            peer_id: Some("peer-a".into()),
            provider: "claude".into(),
            worktree_path: repo_str.into(),
            branch: Some("main".into()),
            ..PeerUpsert::default()
        },
    )
    .expect("upsert peer-a");
    upsert_peer(
        repo_str,
        PeerUpsert {
            peer_id: Some("peer-b".into()),
            provider: "codex".into(),
            worktree_path: repo_str.into(),
            branch: Some("main".into()),
            ..PeerUpsert::default()
        },
    )
    .expect("upsert peer-b");
    register_or_update_lane(
        repo_str,
        "peer-a",
        "main",
        Some(repo_str),
        &[],
        &["src/lib.rs".into()],
        &[],
    )
    .expect("claim peer-a");
    register_or_update_lane(
        repo_str,
        "peer-b",
        "main",
        Some(repo_str),
        &[],
        &["src/lib.rs".into()],
        &[],
    )
    .expect("claim peer-b");

    let mailbox_tmp = TempDir::new().expect("mailbox tmp");
    let coord = CollisionPushCoordinator::new(
        repo_str,
        PushCoordinatorConfig {
            debounce_ms: 500,
            tick_interval_ms: 1_000,
            max_advisories_per_tick: 16,
            max_hops: DEFAULT_MAX_HOPS,
            mailbox_root: Some(mailbox_tmp.path().to_path_buf()),
        },
    );

    // First poll detects overlap and pushes advisories
    let first = coord
        .poll_once(PushTrigger::ClaimMutation, 10_000)
        .expect("first poll");
    assert!(!first.debounced);
    assert!(first.conflicts_detected >= 1);
    assert!(!first.advisories_pushed.is_empty());

    // Immediate poll within debounce window is debounced
    let debounced = coord
        .poll_once(PushTrigger::ClaimMutation, 10_100)
        .expect("debounced poll");
    assert!(debounced.debounced);
    assert!(debounced.advisories_pushed.is_empty());

    // Poll after debounce window suppresses duplicates
    let deduped = coord
        .poll_once(PushTrigger::Tick, 11_000)
        .expect("deduped poll");
    assert!(!deduped.debounced);
    assert!(deduped.advisories_pushed.is_empty());
    assert!(deduped.duplicates_suppressed >= 1);

    // State file permissions are 0600 on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let state_path = lanes_dir(tmp.path()).join("push_watchdog_state.json");
        let mode = fs::metadata(&state_path)
            .expect("push state meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "push_watchdog_state.json must be 0600");
    }

    // Zero working-tree or Git-ref mutations
    assert_eq!(git_head_oid(tmp.path()), head_before);
    assert!(git_status_porcelain(tmp.path()).is_empty());
}

#[test]
fn wayloded_once_runs_opt_in_watchdog_only_when_env_flag_is_set() {
    common::unmetered_spawns();
    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();

    // Seed overlapping claims so push coordinator has something to detect
    register_or_update_lane(
        repo_str,
        "daemon-a",
        "main",
        Some(repo_str),
        &[],
        &["src/lib.rs".into()],
        &[],
    )
    .expect("claim daemon-a");
    register_or_update_lane(
        repo_str,
        "daemon-b",
        "main",
        Some(repo_str),
        &[],
        &["src/lib.rs".into()],
        &[],
    )
    .expect("claim daemon-b");

    let wayloded_bin = env!("CARGO_BIN_EXE_wayloded");
    // The daemon logs; keep it out of the user's real log directory.
    let log_dir = tmp.path().join("logs");

    // 1. With WAYLODE_RESEARCH_WATCHDOG unset: completely inactive, no "watchdog" key in NDJSON.
    let out_off = Command::new(wayloded_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args(["--once", repo_str])
        .env_remove(ENV_FLAG)
        .env_remove(PUSH_DISABLE_ENV_FLAG)
        .output_locked()
        .expect("run wayloded off");
    assert!(
        out_off.status.success(),
        "wayloded off failed: {}",
        String::from_utf8_lossy(&out_off.stderr)
    );
    let json_off: serde_json::Value = serde_json::from_str(
        String::from_utf8_lossy(&out_off.stdout)
            .lines()
            .next()
            .expect("ndjson line"),
    )
    .expect("parse off report");
    assert!(
        json_off.get("watchdog").is_none(),
        "watchdog field must be omitted when WAYLODE_RESEARCH_WATCHDOG is unset: {json_off}"
    );
    assert!(
        !lanes_dir(tmp.path())
            .join("push_watchdog_state.json")
            .exists(),
        "push_watchdog_state.json must not be created when flag is unset"
    );

    // 2. With WAYLODE_RESEARCH_WATCHDOG=1: NDJSON includes "watchdog" summary and pushes advisories.
    let out_on = Command::new(wayloded_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args(["--once", repo_str])
        .env(ENV_FLAG, "1")
        .env_remove(PUSH_DISABLE_ENV_FLAG)
        .output_locked()
        .expect("run wayloded on");
    assert!(
        out_on.status.success(),
        "wayloded on failed: {}",
        String::from_utf8_lossy(&out_on.stderr)
    );
    let json_on: serde_json::Value = serde_json::from_str(
        String::from_utf8_lossy(&out_on.stdout)
            .lines()
            .next()
            .expect("ndjson line"),
    )
    .expect("parse on report");
    let wd = json_on
        .get("watchdog")
        .expect("watchdog summary must be present when WAYLODE_RESEARCH_WATCHDOG=1");
    assert_eq!(wd["collision_push_enabled"], serde_json::json!(true));
    assert!(wd["collision_advisories_pushed"].as_u64().unwrap_or(0) >= 1);
}

#[test]
fn waylode_mcp_lists_the_watchdog_tool_always_and_gates_claim_push_on_env_flag() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();

    // 1. Flag unset: waylode_watchdog_status is advertised, once, in mcp::tools()
    let env_off = common::env::bind_env(&serial)
        .remove(ENV_FLAG)
        .remove(PUSH_DISABLE_ENV_FLAG);
    let listed = |tools: &[serde_json::Value]| {
        tools
            .iter()
            .filter(|t| t["name"].as_str() == Some("waylode_watchdog_status"))
            .count()
    };
    let tools_off = waylode_lib::mcp::tools();
    assert_eq!(
        listed(&tools_off),
        1,
        "waylode_watchdog_status only reads, so it needs no flag"
    );

    // 2. Flag set: the same list
    drop(env_off);
    let _env_on = common::env::bind_env(&serial)
        .set(ENV_FLAG, "1")
        .remove(PUSH_DISABLE_ENV_FLAG);
    let tools_on = waylode_lib::mcp::tools();
    assert_eq!(tools_on, tools_off, "the flag changes no tool");

    // Run waylode-mcp CLI one-shot for waylode_worktree_claim (two overlapping peers)
    // and waylode_watchdog_status.
    let mcp_bin = env!("CARGO_BIN_EXE_waylode-mcp");
    // The server logs; keep it out of the user's real log directory.
    let log_dir = tmp.path().join("logs");

    let claim_a = serde_json::json!({
        "repo_path": repo_str,
        "agent_id": "mcp-peer-a",
        "branch": "main",
        "claimed_files": ["src/lib.rs"]
    })
    .to_string();
    // Claim A with WAYLODE_RESEARCH_WATCHDOG unset: must NOT create push_watchdog_state.json
    let out_a = Command::new(mcp_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args([
            "call",
            "waylode_worktree_claim",
            "--write",
            "--json",
            &claim_a,
        ])
        .env_remove(ENV_FLAG)
        .env_remove(PUSH_DISABLE_ENV_FLAG)
        .output_locked()
        .expect("mcp claim a");
    assert!(
        out_a.status.success(),
        "mcp claim a failed: {}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(
        !lanes_dir(tmp.path())
            .join("push_watchdog_state.json")
            .exists(),
        "waylode_worktree_claim must not touch push_watchdog_state.json when flag is unset"
    );

    // Claim B with WAYLODE_RESEARCH_WATCHDOG=1: overlapping claim must trigger collision push
    let claim_b = serde_json::json!({
        "repo_path": repo_str,
        "agent_id": "mcp-peer-b",
        "branch": "main",
        "claimed_files": ["src/lib.rs"]
    })
    .to_string();
    let out_b = Command::new(mcp_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args([
            "call",
            "waylode_worktree_claim",
            "--write",
            "--json",
            &claim_b,
        ])
        .env(ENV_FLAG, "1")
        .env_remove(PUSH_DISABLE_ENV_FLAG)
        .output_locked()
        .expect("mcp claim b");
    assert!(
        out_b.status.success(),
        "mcp claim b failed: {}",
        String::from_utf8_lossy(&out_b.stderr)
    );

    // Verify collision advisory was pushed to peer messages
    let page = read_messages(repo_str, None, 0).expect("read peer messages");
    assert!(
        page.messages.iter().any(|m| m.kind == "collision_advisory"),
        "overlapping waylode_worktree_claim under WAYLODE_RESEARCH_WATCHDOG=1 must push collision_advisory, got {:?}",
        page.messages
    );

    // Call waylode_watchdog_status read-only via waylode-mcp
    let status_args = serde_json::json!({ "repo_path": repo_str }).to_string();
    let out_status = Command::new(mcp_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args(["call", "waylode_watchdog_status", "--json", &status_args])
        .env(ENV_FLAG, "1")
        .output_locked()
        .expect("mcp watchdog status");
    assert!(
        out_status.status.success(),
        "mcp watchdog status failed: {}",
        String::from_utf8_lossy(&out_status.stderr)
    );
    let status_json: serde_json::Value =
        serde_json::from_slice(&out_status.stdout).expect("parse watchdog status json");
    assert_eq!(status_json["ok"], serde_json::json!(true));
    assert_eq!(
        status_json["collision_push_enabled"],
        serde_json::json!(true)
    );
    assert_eq!(status_json["report"]["lanes_checked"], serde_json::json!(2));

    // Without the flag it answers the same way, and says that nothing is pushed.
    let out_plain = Command::new(mcp_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args(["call", "waylode_watchdog_status", "--json", &status_args])
        .env_remove(ENV_FLAG)
        .output_locked()
        .expect("mcp watchdog status without the flag");
    assert!(
        out_plain.status.success(),
        "{}",
        String::from_utf8_lossy(&out_plain.stderr)
    );
    let plain: serde_json::Value =
        serde_json::from_slice(&out_plain.stdout).expect("parse watchdog status json");
    assert_eq!(plain["collision_push_enabled"], serde_json::json!(false));
    assert_eq!(plain["report"]["lanes_checked"], serde_json::json!(2));

    // Pull-only waylode_worktree_radar remains available and unaffected
    let radar_args = serde_json::json!({ "repo_path": repo_str }).to_string();
    let out_radar = Command::new(mcp_bin)
        .env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
        .args(["call", "waylode_worktree_radar", "--json", &radar_args])
        .env_remove(ENV_FLAG)
        .output_locked()
        .expect("mcp radar");
    assert!(
        out_radar.status.success(),
        "waylode_worktree_radar must remain working when watchdog is off: {}",
        String::from_utf8_lossy(&out_radar.stderr)
    );
}
