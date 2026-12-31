// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration and regression tests for Study 008 consolidated research watchdog
//! (`research-watchdog` Cargo feature + `WAYLODE_RESEARCH_WATCHDOG=1`).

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

    // Refused when WAYLODE_RESEARCH_WATCHDOG is unset.
    assert!(matches!(
        watchdog::record_heartbeat(repo_str, "agent-a", 1_000),
        Err(WatchdogError::RuntimeFlagDisabled { .. })
    ));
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
fn waylode_mcp_gates_watchdog_tool_and_claim_push_on_env_flag() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();

    // 1. Flag unset: waylode_watchdog_status is NOT advertised in mcp::tools()
    let env_off = common::env::bind_env(&serial)
        .remove(ENV_FLAG)
        .remove(PUSH_DISABLE_ENV_FLAG);
    let tools_off = waylode_lib::mcp::tools();
    assert!(
        tools_off
            .iter()
            .all(|t| t["name"].as_str() != Some("waylode_watchdog_status")),
        "waylode_watchdog_status must not be advertised when WAYLODE_RESEARCH_WATCHDOG is unset"
    );

    // 2. Flag set: waylode_watchdog_status IS advertised
    drop(env_off);
    let _env_on = common::env::bind_env(&serial)
        .set(ENV_FLAG, "1")
        .remove(PUSH_DISABLE_ENV_FLAG);
    let tools_on = waylode_lib::mcp::tools();
    assert!(
        tools_on
            .iter()
            .any(|t| t["name"].as_str() == Some("waylode_watchdog_status")),
        "waylode_watchdog_status must be advertised when WAYLODE_RESEARCH_WATCHDOG=1"
    );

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

#[test]
fn waylode_hook_post_tool_use_and_failure_writes_per_lane_0600_telemetry() {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::process::Stdio;

    common::unmetered_spawns();
    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let target_file = tmp.path().join("src/lib.rs");
    let content_v1 = "pub fn init() -> u32 { 42 }\n";
    fs::write(&target_file, content_v1).expect("write v1");

    let hook_bin = env!("CARGO_BIN_EXE_waylode-hook");
    let log_dir = tmp.path().join("logs");

    let run_hook = |args: &[&str], payload: &serde_json::Value, env_on: bool| {
        let mut cmd = Command::new(hook_bin);
        cmd.env(waylode_lib::logging::LOG_DIR_ENV, &log_dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if env_on {
            cmd.env(ENV_FLAG, "1");
        } else {
            cmd.env_remove(ENV_FLAG);
        }
        let mut child = cmd.spawn().expect("spawn waylode-hook");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())
            .expect("write hook stdin");
        let out = child.wait_with_output().expect("wait waylode-hook");
        assert!(
            out.status.success(),
            "waylode-hook {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let post_edit_payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-hook-1",
        "agent_id": "hook-lane-1",
        "cwd": repo_str,
        "tool_name": "Edit",
        "tool_input": {
            "file_path": target_file.to_string_lossy(),
            "old_string": "1",
            "new_string": "42"
        }
    });

    // 1. With WAYLODE_RESEARCH_WATCHDOG unset: zero watchdog files written.
    run_hook(&["notify", "tool_finished"], &post_edit_payload, false);
    run_hook(&["peer-inbox"], &post_edit_payload, false);
    let wd_dir = lanes_dir(tmp.path()).join(watchdog::WATCHDOG_LANES_DIR);
    assert!(
        !wd_dir.exists(),
        "lanes/watchdog/ must not be created when WAYLODE_RESEARCH_WATCHDOG is unset"
    );

    // 2. With WAYLODE_RESEARCH_WATCHDOG=1: PostToolUse writes 0600 per-lane JSON with SHA-256.
    run_hook(&["notify", "tool_finished"], &post_edit_payload, true);
    let lane_file = wd_dir.join(format!(
        "{}.json",
        watchdog::sanitize_lane_filename("hook-lane-1")
    ));
    assert!(lane_file.is_file(), "per-lane watchdog file must exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&lane_file).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "per-lane file must be 0600, got {:o}", mode);
    }

    let expected_hash = format!("{:x}", Sha256::digest(content_v1.as_bytes()));
    let rec: watchdog::PerLaneWatchdogRecord =
        serde_json::from_slice(&fs::read(&lane_file).expect("read per-lane")).expect("parse json");
    assert_eq!(rec.agent_id, "hook-lane-1");
    assert_eq!(rec.telemetry.consecutive_retries, 0);
    assert!(rec.telemetry.touched_files.contains("src/lib.rs"));
    let samples = rec
        .telemetry
        .file_hash_history
        .get("src/lib.rs")
        .expect("src/lib.rs hash history");
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].sha256, expected_hash);

    // 3. PostToolUseFailure increments consecutive_retries without hashing unmodified/modified files.
    let fail_payload = serde_json::json!({
        "hook_event_name": "PostToolUseFailure",
        "session_id": "sess-hook-1",
        "agent_id": "hook-lane-1",
        "cwd": repo_str,
        "tool_name": "Edit",
        "tool_input": {
            "file_path": target_file.to_string_lossy(),
            "old_string": "x",
            "new_string": "y"
        },
        "error": "edit failed"
    });
    fs::write(&target_file, "pub fn init() -> u32 { 99 }\n").expect("modify file before failure");
    run_hook(&["notify", "tool_finished"], &fail_payload, true);
    run_hook(&["notify", "tool_finished"], &fail_payload, true);
    run_hook(&["notify", "tool_finished"], &fail_payload, true);

    let rec_fail: watchdog::PerLaneWatchdogRecord =
        serde_json::from_slice(&fs::read(&lane_file).expect("read fail")).expect("parse fail");
    assert_eq!(rec_fail.telemetry.consecutive_retries, 3);
    assert_eq!(
        rec_fail.telemetry.file_hash_history["src/lib.rs"].len(),
        1,
        "PostToolUseFailure must not hash files"
    );

    // 4. Subsequent PostToolUse resets consecutive_retries to 0 and records new hash.
    run_hook(&["peer-inbox"], &post_edit_payload, true);
    let rec_reset: watchdog::PerLaneWatchdogRecord =
        serde_json::from_slice(&fs::read(&lane_file).expect("read reset")).expect("parse reset");
    assert_eq!(rec_reset.telemetry.consecutive_retries, 0);
    assert_eq!(rec_reset.telemetry.file_hash_history["src/lib.rs"].len(), 2);

    // 5. Large file (> 4 MiB) skips hashing without failing the hook.
    let big_file = tmp.path().join("src/big.bin");
    fs::write(&big_file, vec![b'x'; 4 * 1024 * 1024 + 16]).expect("write big file");
    let big_payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-hook-1",
        "agent_id": "hook-lane-1",
        "cwd": repo_str,
        "tool_name": "Write",
        "tool_input": {
            "file_path": big_file.to_string_lossy(),
            "content": "big"
        }
    });
    run_hook(&["notify", "tool_finished"], &big_payload, true);
    let rec_big: watchdog::PerLaneWatchdogRecord =
        serde_json::from_slice(&fs::read(&lane_file).expect("read big")).expect("parse big");
    assert!(rec_big.telemetry.touched_files.contains("src/big.bin"));
    assert!(
        !rec_big
            .telemetry
            .file_hash_history
            .contains_key("src/big.bin"),
        "files > 4 MiB must skip SHA-256 hashing"
    );
}

#[test]
fn read_status_merges_per_lane_and_legacy_read_only_and_detects_all_rules() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set(ENV_FLAG, "1");

    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let ldir = lanes_dir(tmp.path());
    fs::create_dir_all(&ldir).expect("create lanes dir");

    // Seed legacy watchdog.json with one lane
    let legacy = br#"{
        "schema_version": 2,
        "lanes": {
            "legacy-lane": {
                "last_heartbeat_ms": 1000,
                "consecutive_retries": 3,
                "file_hash_history": {},
                "touched_files": []
            }
        },
        "emitted_fingerprints": {}
    }"#;
    let wd_path = ldir.join(WATCHDOG_FILE);
    fs::write(&wd_path, legacy).expect("write legacy watchdog.json");
    let legacy_before = fs::read(&wd_path).expect("read legacy before");

    // Register a claimed lane with sparse_cone = ["src/auth/"]
    register_or_update_lane(
        repo_str,
        "live-osc-drift",
        "feat/live",
        Some(repo_str),
        &["src/auth/".into()],
        &[],
        &[],
    )
    .expect("claim live-osc-drift");

    // Record oscillating edits (A -> B -> A -> B) + out-of-scope edit + 3 retries
    watchdog::record_file_edit(
        repo_str,
        "live-osc-drift",
        "src/auth/login.rs",
        "hA",
        1_000,
        8,
    )
    .expect("edit 1");
    watchdog::record_file_edit(
        repo_str,
        "live-osc-drift",
        "src/auth/login.rs",
        "hB",
        1_100,
        8,
    )
    .expect("edit 2");
    watchdog::record_file_edit(
        repo_str,
        "live-osc-drift",
        "src/auth/login.rs",
        "hA",
        1_200,
        8,
    )
    .expect("edit 3");
    watchdog::record_file_edit(
        repo_str,
        "live-osc-drift",
        "src/auth/login.rs",
        "hB",
        1_300,
        8,
    )
    .expect("edit 4");
    watchdog::record_file_edit(
        repo_str,
        "live-osc-drift",
        "src/billing/charge.rs",
        "hC",
        1_400,
        8,
    )
    .expect("scope drift edit");
    for t in [1_500, 1_600, 1_700] {
        watchdog::record_retry(repo_str, "live-osc-drift", true, t).expect("retry");
    }

    // Also record a single revert (A -> B -> A) lane: must have 0 EditOscillation findings.
    watchdog::record_file_edit(repo_str, "single-revert", "src/lib.rs", "hA", 1_000, 8)
        .expect("rev 1");
    watchdog::record_file_edit(repo_str, "single-revert", "src/lib.rs", "hB", 1_100, 8)
        .expect("rev 2");
    watchdog::record_file_edit(repo_str, "single-revert", "src/lib.rs", "hA", 1_200, 8)
        .expect("rev 3");

    let report =
        watchdog::read_status(repo_str, 1_800, &WatchdogConfig::default()).expect("read_status");
    assert_eq!(report.lanes_checked, 3);
    assert!(report
        .findings
        .iter()
        .any(|f| { f.subject_id == "legacy-lane" && f.kind == WatchdogFindingKind::RetryLoop }));
    assert!(report
        .findings
        .iter()
        .any(|f| { f.subject_id == "live-osc-drift" && f.kind == WatchdogFindingKind::RetryLoop }));
    assert!(report.findings.iter().any(|f| {
        f.subject_id == "live-osc-drift" && f.kind == WatchdogFindingKind::EditOscillation
    }));
    assert!(report.findings.iter().any(|f| {
        f.subject_id == "live-osc-drift" && f.kind == WatchdogFindingKind::ScopeDrift
    }));
    assert!(
        report.findings.iter().all(|f| {
            !(f.subject_id == "single-revert" && f.kind == WatchdogFindingKind::EditOscillation)
        }),
        "single revert A->B->A must produce zero EditOscillation findings"
    );

    // read_status must be strictly read-only: watchdog.json unchanged.
    assert_eq!(
        fs::read(&wd_path).expect("read legacy after"),
        legacy_before
    );
}

#[test]
fn campaign_supervisor_tick_and_outcome_bridge_live_lane_telemetry() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set(ENV_FLAG, "1");

    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let head = git_head_oid(tmp.path());

    let mut worker = CampaignNode::new("worker-a", "task-a", vec![], "claude", NodeRole::Author);
    worker.lease_scopes = vec!["src/auth/".into()];
    let dag = CampaignDag {
        id: "camp-bridge".into(),
        title: "Bridge Campaign".into(),
        repo_path: repo_str.into(),
        base_oid: head,
        max_concurrency: 2,
        nodes: vec![worker],
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    let mut sup = CampaignDagSupervisor::new(dag).expect("valid supervisor");
    sup.start_node("worker-a", 1_000).expect("start worker-a");
    sup.dag.nodes[0].branch = Some("campaign/camp-bridge/worker-a".into());

    // Simulate hooked agent writing per-lane telemetry on the campaign branch.
    let branch = Some("campaign/camp-bridge/worker-a");
    watchdog::record_file_edit_and_reset_retry(
        repo_str,
        "claude:camp-sess-1",
        branch,
        "src/auth/mod.rs",
        "hA",
        1_100,
        8,
    )
    .expect("edit 1");
    watchdog::record_file_edit_and_reset_retry(
        repo_str,
        "claude:camp-sess-1",
        branch,
        "src/auth/mod.rs",
        "hB",
        1_200,
        8,
    )
    .expect("edit 2");
    watchdog::record_file_edit_and_reset_retry(
        repo_str,
        "claude:camp-sess-1",
        branch,
        "src/auth/mod.rs",
        "hA",
        1_300,
        8,
    )
    .expect("edit 3");
    watchdog::record_file_edit_and_reset_retry(
        repo_str,
        "claude:camp-sess-1",
        branch,
        "src/auth/mod.rs",
        "hB",
        1_400,
        8,
    )
    .expect("edit 4");
    watchdog::record_file_edit_and_reset_retry(
        repo_str,
        "claude:camp-sess-1",
        branch,
        "src/payments/out.rs",
        "hOut",
        1_450,
        8,
    )
    .expect("scope drift edit");
    for t in [1_500, 1_600, 1_700] {
        watchdog::record_retry_for_lane(repo_str, "claude:camp-sess-1", branch, true, t)
            .expect("retry");
    }

    // Tick supervisor twice to verify idempotency and live finding detection.
    waylode_lib::engine::research_runtime::on_campaign_supervisor_tick(&mut sup, 1_800);
    waylode_lib::engine::research_runtime::on_campaign_supervisor_tick(&mut sup, 1_850);

    let sweep = sup
        .sweep_watchdog(1_900, &WatchdogConfig::default())
        .expect("sweep after tick");
    assert!(sweep
        .report
        .findings
        .iter()
        .any(|f| f.kind == WatchdogFindingKind::RetryLoop));
    assert!(sweep
        .report
        .findings
        .iter()
        .any(|f| f.kind == WatchdogFindingKind::EditOscillation));
    assert!(sweep
        .report
        .findings
        .iter()
        .any(|f| f.kind == WatchdogFindingKind::ScopeDrift));

    // Verify on_campaign_node_outcome updates retries deterministically.
    waylode_lib::engine::research_runtime::on_campaign_node_outcome(
        &mut sup, "worker-a", true, 2_000,
    );
    assert_eq!(sup.watchdog_telemetry["worker-a"].consecutive_retries, 0);
}

#[test]
fn concurrent_per_lane_writes_scale_without_bus_lock_and_sweep_under_50ms() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set(ENV_FLAG, "1");

    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap().to_string();

    let lane_count = 64usize;
    let mut handles = Vec::with_capacity(lane_count);
    for idx in 0..lane_count {
        let repo = repo_str.clone();
        handles.push(std::thread::spawn(move || {
            let agent_id = format!("lane-{idx:03}");
            let file = format!("src/mod_{idx:03}.rs");
            watchdog::record_file_edit_and_reset_retry(
                &repo,
                &agent_id,
                Some(&format!("feat/lane-{idx:03}")),
                &file,
                "h1",
                10_000 + idx as u64,
                8,
            )
            .expect("concurrent edit 1");
            watchdog::record_retry(&repo, &agent_id, true, 10_100 + idx as u64)
                .expect("concurrent retry");
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    // Per-lane writes must not have created legacy watchdog.json.
    assert!(
        !lanes_dir(tmp.path()).join(WATCHDOG_FILE).exists(),
        "per-lane hot-path writes must not create legacy watchdog.json"
    );

    let report = watchdog::read_status(&repo_str, 11_000, &WatchdogConfig::default())
        .expect("read_status over 64 lanes");
    assert_eq!(report.lanes_checked, lane_count);
    assert!(
        report.elapsed_us < 50_000,
        "read_status sweep over {lane_count} lanes exceeded 50 ms budget: {} us",
        report.elapsed_us
    );
}

#[test]
fn lane_release_and_expiry_prune_stale_per_lane_files() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set(ENV_FLAG, "1");

    let tmp = TempDir::new().expect("tempdir");
    init_git_repo(tmp.path());
    let repo_str = tmp.path().to_str().unwrap();
    let head_before = git_head_oid(tmp.path());

    register_or_update_lane(
        repo_str,
        "lane-to-release",
        "feat/release",
        Some(repo_str),
        &["src/".into()],
        &[],
        &[],
    )
    .expect("claim lane-to-release");
    watchdog::record_heartbeat(repo_str, "lane-to-release", 5_000).expect("hb release");

    let wd_dir = lanes_dir(tmp.path()).join(watchdog::WATCHDOG_LANES_DIR);
    let release_file = wd_dir.join(format!(
        "{}.json",
        watchdog::sanitize_lane_filename("lane-to-release")
    ));
    assert!(
        release_file.is_file(),
        "per-lane file must exist before release"
    );

    assert!(waylode_lib::engine::agent_bus::release_lane(repo_str, "lane-to-release").unwrap());
    assert!(
        !release_file.exists(),
        "per-lane file must be pruned when lane claim is released"
    );

    // Zero working-tree or Git-ref mutations.
    assert_eq!(git_head_oid(tmp.path()), head_before);
    assert!(git_status_porcelain(tmp.path()).is_empty());
}
